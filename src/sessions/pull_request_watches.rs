//! The Watches of the pull requests a Session links (ADR-0111): which follow
//! them, how long each holds its Session Monitoring, what each remembers, and
//! what its Agent has yet to be told of what they found.
//!
//! The Server runs them, so they are kept with the links they follow rather
//! than among the Watches a Provider runs: no Provider process is held open
//! for one, none is lost with one, and each is stored, so a restarted Server
//! says at once which Sessions are Monitoring. What polls the Forge lives
//! outside this store ([`SessionStore::hear_pull_request_watches`] tells it
//! what is to be looked at now); all it finds lands here, in the one lock
//! under which a person or an Agent stops a Watch, so whichever came last
//! stands.
//!
//! What a Watch finds for its Agent is owed it from here until a Provider
//! takes it, through any restart: it heads the Session's next Turn, whatever
//! begins that, and the Turn says so in a Watch Outcome.

use crate::{
    forge::pr_watch::{
        PullRequestWatch,
        closing::{ClosedPullRequests, closed_by},
    },
    protocol::{
        Activity, ActivityId, ActivityStatus, AutoSettle, CheckoutAssociation, PullRequestRef,
        PullRequestState, PullRequestWatchSummary, PullRequestWatchUntil, RepositoryId,
        SessionChange, SessionId, SessionListItem, SessionPullRequestLink, SessionTimestamp,
        TurnId, WatchKind, WatchSummary,
    },
    provider::{PullRequestWatchReport, PullRequestWatchUpdate, Report},
    storage::{StorageSink, StoredPullRequestWatch},
};

use super::{
    PullRequestLinkError, SessionRecord, SessionStore, SessionStoreState,
    pull_request_links::with_link,
};

/// How many times in a row waking an Agent may fail before what it was to be
/// told waits for its Session's next Turn instead.
pub(crate) const WAKE_ATTEMPTS: u32 = 3;
/// The most updates of one pull request an Agent is owed at once: past it the
/// oldest goes, its news since overtaken.
const OWED_UPDATES: usize = 5;
/// How much later a Forge must have answered for that alone to be told, and
/// stored: a Watch is polled far more often than anything comes of it.
const CHECKED_AT_STEP_MS: u64 = 10 * 60 * 1000;

/// What whatever polls pull requests is to act on at once, rather than at its
/// next sweep.
#[derive(Clone, Debug)]
pub(crate) enum PullRequestWatchNotice {
    /// Read this one now: a Watch of it started, its branch was pushed, or it
    /// was seen to have ended.
    Read(PullRequestRef),
    /// The Session's own Agent just ran something that merges or closes a
    /// pull request, so those it watches are read now.
    AgentClosed(SessionId),
    /// A Turn of a Session watching a pull request settled, having perhaps
    /// moved or pushed its branch.
    TurnSettled {
        session_id: SessionId,
        checkout: CheckoutAssociation,
    },
    /// Waking the Session's Agent to be told what it is owed failed.
    WakeFailed(SessionId),
}

/// A pull request a Session's Agent merges or closes itself, which it is not
/// woken to hear of.
#[derive(Debug)]
pub(super) struct Closing {
    /// The Command doing it.
    activity: ActivityId,
    /// Which it names.
    closes: ClosedPullRequests,
    /// Whether it has finished, having done so as far as it says.
    finished: bool,
}

/// One Watch following a pull request now, as it stood when asked of.
#[derive(Clone, Debug)]
pub(crate) struct WatchedTarget {
    pub(crate) session_id: SessionId,
    pub(crate) pull_request: PullRequestRef,
    pub(crate) watch: PullRequestWatch,
    /// The branch its head is, as last read.
    pub(crate) head_branch: Option<String>,
    /// Whether the pull request was last read as merged, so that nothing more
    /// need be read of it to say so.
    pub(crate) merged: bool,
}

/// What one look at a pull request found for one Watch of it.
#[derive(Clone, Debug)]
pub(crate) struct WatchFinding {
    pub(crate) pull_request: PullRequestRef,
    /// The Watch looked for, as it stood as the look began.
    pub(crate) watch: PullRequestWatch,
    /// When the Forge answered.
    pub(crate) checked_at: SessionTimestamp,
    pub(crate) outcome: WatchOutcome,
    /// What its Agent is to be told.
    pub(crate) update: Option<PullRequestWatchUpdate>,
}

/// Whether a Watch goes on.
#[derive(Clone, Debug)]
pub(crate) enum WatchOutcome {
    /// It does, its pull request having moved in nothing.
    Unmoved,
    /// It does, remembering this.
    GoesOn(Box<PullRequestWatch>),
    /// It ends, the next to go on from this, or from what it last remembered.
    Ends(Option<Box<PullRequestWatch>>),
}

impl StoredPullRequestWatch {
    /// Whether it holds its Session Monitoring, the pull request being
    /// `link`'s: its Watch waits on checks or a merge, or the merge is still
    /// to be told.
    fn holds(&self, link: &SessionPullRequestLink) -> bool {
        let merged = link
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.state == PullRequestState::Merged);
        self.active
            .as_ref()
            .is_some_and(|watch| merged || watch.holds())
            || (self.wakes()
                && self
                    .owed
                    .iter()
                    .any(PullRequestWatchUpdate::tells_of_a_merge))
    }

    /// Whether its Agent is to be woken to be told what it is owed.
    fn wakes(&self) -> bool {
        !self.owed.is_empty() && self.failed_wakes < WAKE_ATTEMPTS
    }

    /// Ends whatever follows the pull request, the next Watch of it to go on
    /// from `last` or else from what this one remembered. Answers whether any
    /// did.
    fn end(&mut self, last: Option<PullRequestWatch>) -> bool {
        let Some(ended) = self.active.take() else {
            return false;
        };
        self.ended = Some(last.unwrap_or(ended));
        self.last_checked_at = None;
        true
    }

    fn owe(&mut self, update: PullRequestWatchUpdate) {
        self.owed.push(update);
        let past = self.owed.len().saturating_sub(OWED_UPDATES);
        self.owed.drain(..past);
        self.failed_wakes = 0;
    }
}

impl SessionRecord {
    fn watch_of(&mut self, pull_request: &PullRequestRef) -> Option<&mut StoredPullRequestWatch> {
        self.pull_request_watches
            .iter_mut()
            .find(|watch| watch.pull_request.same_as(pull_request))
    }

    /// Whether any pull request it links is being watched.
    fn watches_pull_requests(&self) -> bool {
        self.pull_request_watches
            .iter()
            .any(|watch| watch.active.is_some())
    }

    /// Whether its Agent is to be woken to be told what a Watch found.
    pub(super) fn owes_watch_wake(&self) -> bool {
        self.pull_request_watches
            .iter()
            .any(StoredPullRequestWatch::wakes)
    }

    /// Whether its Agent has yet to be told anything a Watch found.
    pub(super) fn owes_watch_updates(&self) -> bool {
        self.pull_request_watches
            .iter()
            .any(|watch| !watch.owed.is_empty())
    }

    /// Since when a Watch of a pull request has held it Monitoring, the
    /// earliest of those that do.
    pub(super) fn pull_requests_hold_since(&self) -> Option<SessionTimestamp> {
        self.pull_request_watches
            .iter()
            .filter_map(|watch| watch.holding_since)
            .min()
    }

    /// The Watches of pull requests holding it Monitoring, as its readers are
    /// told of them.
    pub(super) fn holding_pull_request_watches(&self) -> impl Iterator<Item = WatchSummary> {
        self.pull_request_watches.iter().filter_map(|watch| {
            Some(WatchSummary {
                description: format!("Watching pull request #{}", watch.pull_request.number),
                started_at: watch.holding_since?,
                kind: WatchKind::PullRequest,
            })
        })
    }

    /// Dresses `links`, about to be every pull request it links, in their
    /// Watches as they stand at `now`, letting go of any of a pull request
    /// linked no more.
    pub(super) fn dress_links(
        &mut self,
        links: &mut [SessionPullRequestLink],
        now: SessionTimestamp,
    ) {
        self.pull_request_watches.retain(|watch| {
            links
                .iter()
                .any(|link| link.pull_request.same_as(&watch.pull_request))
        });
        for link in links {
            link.watch = None;
            let Some(held) = self.watch_of(&link.pull_request) else {
                continue;
            };
            let holding = held.holds(link);
            held.holding_since = held.holding_since.or(Some(now)).filter(|_| holding);
            let Some(watch) = &held.active else {
                continue;
            };
            link.watch = Some(PullRequestWatchSummary {
                until: watch.until,
                holding,
                checks_pending: watch.checks_pending,
                started_at: watch.started_at,
                last_checked_at: held.last_checked_at,
            });
        }
    }
}

impl SessionStore {
    /// Where whatever polls pull requests hears from now on what it is to
    /// look at before its next sweep, in place of wherever that was told
    /// before.
    pub(crate) fn hear_pull_request_watches(
        &self,
    ) -> tokio::sync::mpsc::UnboundedReceiver<PullRequestWatchNotice> {
        let (notices, heard) = tokio::sync::mpsc::unbounded_channel();
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .pull_request_watch_notices = Some(notices);
        heard
    }

    /// Has `session_id` watch the pull request `link` names, linking it first
    /// where it is not: until `until` says, or until its checks finish where
    /// that goes unsaid. One watched already goes on as it was but for
    /// `until`. `checks_running` is whether checks were just seen running,
    /// so what they come to is told however soon it is. Answers every link
    /// the Session has after.
    pub(crate) fn watch_pull_request(
        &self,
        session_id: SessionId,
        mut link: SessionPullRequestLink,
        until: Option<PullRequestWatchUntil>,
        checks_running: bool,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let now = state.next_timestamp();
        link.linked_at = now;
        let pull_request = link
            .pull_request
            .normalized()
            .ok_or(PullRequestLinkError::InvalidPullRequest)?;
        let links = with_link(state.linked_pull_requests(session_id)?, link)?;
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return Err(PullRequestLinkError::Storage);
        };
        if record.watch_of(&pull_request).is_none() {
            record
                .pull_request_watches
                .push(StoredPullRequestWatch::unwatched(pull_request.clone()));
        }
        let held = record.watch_of(&pull_request).expect("it was just added");
        let starts = held.active.is_none();
        match &mut held.active {
            Some(watch) => {
                let until = until.unwrap_or(watch.until);
                if until != watch.until && until == PullRequestWatchUntil::Merged {
                    // Waiting for the merge is a wait of its own, counted
                    // from here.
                    held.holding_since = None;
                }
                watch.until = until;
            }
            None => {
                held.active = Some(PullRequestWatch::starting(
                    now,
                    until.unwrap_or_default(),
                    held.ended.as_ref(),
                    checks_running,
                ));
                held.holding_since = Some(now);
                // What the last Watch still had to say of it is said by its
                // being watched again.
                held.owed.clear();
                held.failed_wakes = 0;
            }
        }
        let links = state.change_pull_request_links(&self.storage, session_id, links)?;
        if starts {
            state.tell_pull_request_watcher(PullRequestWatchNotice::Read(pull_request));
        }
        Ok(links)
    }

    /// Has `session_id` watch `pull_request` no more, linked still, its Agent
    /// told nothing more of it. Answers every link the Session has after.
    pub(crate) fn unwatch_pull_request(
        &self,
        session_id: SessionId,
        pull_request: &PullRequestRef,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let links = state.linked_pull_requests(session_id)?;
        let ended = state
            .sessions
            .get_mut(&session_id)
            .and_then(|record| record.watch_of(pull_request))
            .is_some_and(|held| {
                let owed = !held.owed.is_empty();
                held.owed.clear();
                held.end(None) || owed
            });
        if !ended {
            return Ok(links);
        }
        state.change_pull_request_links(&self.storage, session_id, links)
    }

    /// Stops every Watch of a pull request `session_id` has, its Agent told
    /// nothing more of any: what interrupting a Session that is Monitoring
    /// does, and what becomes of them where its Provider cannot be woken.
    pub(crate) fn end_pull_request_watches(&self, session_id: SessionId) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .end_pull_request_watches(&self.storage, session_id);
    }

    /// Ends the Watches of every Session left alone, as of `now`, for as long
    /// as `auto_settle` has one set aside on its own. One a Watch still holds
    /// is Monitoring, and never left alone.
    pub(crate) fn end_abandoned_pull_request_watches(
        &self,
        auto_settle: AutoSettle,
        now: SessionTimestamp,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let abandoned = state
            .sessions
            .iter()
            .filter(|(_, record)| {
                record.watches_pull_requests()
                    && record.pull_requests_hold_since().is_none()
                    && !record.owes_watch_wake()
                    && auto_settle.settles(
                        &SessionListItem::Readable(Box::new(record.summary.clone())),
                        now,
                    )
            })
            .map(|(session_id, _)| *session_id)
            .collect::<Vec<_>>();
        for session_id in abandoned {
            state.end_pull_request_watches(&self.storage, session_id);
        }
    }

    /// Every Watch following a pull request now, whether or not its Session's
    /// history is held.
    pub(crate) fn watched_pull_requests(&self) -> Vec<WatchedTarget> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut targets = state
            .sessions
            .iter()
            .flat_map(|(session_id, record)| {
                record.pull_request_watches.iter().filter_map(|held| {
                    let snapshot = record
                        .snapshot
                        .linked_pull_requests
                        .iter()
                        .find(|link| link.pull_request.same_as(&held.pull_request))
                        .and_then(|link| link.snapshot.as_ref());
                    Some(WatchedTarget {
                        session_id: *session_id,
                        pull_request: held.pull_request.clone(),
                        watch: held.active.clone()?,
                        head_branch: snapshot.map(|snapshot| snapshot.head_branch.clone()),
                        merged: snapshot
                            .is_some_and(|snapshot| snapshot.state == PullRequestState::Merged),
                    })
                })
            })
            .collect::<Vec<_>>();
        targets.sort_by_key(|target| target.watch.started_at);
        targets
    }

    /// Lands `findings`, what one pass found for `session_id`'s Watches, all
    /// at once, so what they have to say is told together. Each lands only
    /// where the Watch it is for still follows its pull request: one stopped,
    /// or stopped and started again, while the Forge was read stays as that
    /// left it. Answers whether its Agent is to be woken.
    pub(crate) fn record_watch_findings(
        &self,
        session_id: SessionId,
        findings: Vec<WatchFinding>,
    ) -> bool {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return false;
        };
        let mut landed = false;
        let mut owes = false;
        for finding in findings {
            let number = finding.pull_request.number;
            let by_the_agent = record
                .pull_request_closings
                .iter()
                .any(|closing| closing.closes.includes(number));
            let Some(held) = record.watch_of(&finding.pull_request) else {
                continue;
            };
            let Some(watch) = held
                .active
                .as_mut()
                .filter(|watch| watch.started_at == finding.watch.started_at)
            else {
                continue;
            };
            let nothing_new = match &finding.outcome {
                WatchOutcome::Unmoved => true,
                WatchOutcome::GoesOn(next) => **next == *watch,
                WatchOutcome::Ends(_) => false,
            };
            // That it was looked at and nothing came of it is kept, and told,
            // only every so often.
            if nothing_new
                && finding.update.is_none()
                && held.last_checked_at.is_some_and(|before| {
                    finding.checked_at.0.saturating_sub(before.0) < CHECKED_AT_STEP_MS
                })
            {
                continue;
            }
            landed = true;
            held.last_checked_at = Some(finding.checked_at);
            let ends = matches!(finding.outcome, WatchOutcome::Ends(_));
            match finding.outcome {
                WatchOutcome::Unmoved => {}
                WatchOutcome::GoesOn(next) => {
                    let until = watch.until;
                    // A push while the Forge was read: what it said of the
                    // checks is of the head before.
                    let reopened =
                        watch.checks_pending.is_none() && finding.watch.checks_pending.is_some();
                    if watch.checks_pending == Some(false) && next.checks_pending == Some(true) {
                        // Checks of a new head are a wait of their own.
                        held.holding_since = None;
                    }
                    *watch = *next;
                    // Whoever watches says until when, whatever was read.
                    watch.until = until;
                    if reopened {
                        watch.checks_pending = None;
                    }
                }
                WatchOutcome::Ends(last) => {
                    held.end(last.map(|last| *last));
                }
            }
            if let Some(update) = finding.update {
                // The Agent needs no telling of what it did itself.
                if ends && by_the_agent && update.tells_of_an_end() {
                    continue;
                }
                held.owe(update);
                owes = true;
            }
        }
        if landed {
            state.sync_pull_request_watches(&self.storage, session_id);
        }
        owes
    }

    /// Takes up that `branch` of `repository` was just pushed, by whatever
    /// pushed it: every Watch of a pull request it is the head of waits for
    /// the checks of the new head from here, and the pull request is read
    /// now.
    pub(crate) fn branch_pushed(&self, repository: &RepositoryId, branch: &str) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut pushed = Vec::new();
        for (session_id, record) in &mut state.sessions {
            let here = record
                .summary
                .session
                .checkout
                .as_ref()
                .is_some_and(|checkout| checkout.repository == *repository);
            if !here {
                continue;
            }
            let links = &record.snapshot.linked_pull_requests;
            for held in &mut record.pull_request_watches {
                let heads = links
                    .iter()
                    .find(|link| link.pull_request.same_as(&held.pull_request))
                    .and_then(|link| link.snapshot.as_ref())
                    .is_none_or(|snapshot| snapshot.head_branch == branch);
                if let Some(watch) = held.active.as_mut().filter(|_| heads) {
                    if watch.checks_pending == Some(false) {
                        held.holding_since = None;
                    }
                    watch.checks_pending = None;
                    pushed.push((*session_id, held.pull_request.clone()));
                }
            }
        }
        for (session_id, pull_request) in pushed {
            state.sync_pull_request_watches(&self.storage, session_id);
            state.tell_pull_request_watcher(PullRequestWatchNotice::Read(pull_request));
        }
    }

    /// Lets go of what `session_id`'s Agent had finished merging or closing
    /// by `seen`, now that each was read past it: whatever ends from here, a
    /// merge it left to land by itself among them, is news.
    pub(crate) fn forget_agent_closings(&self, session_id: SessionId, seen: &[ActivityId]) {
        if let Some(record) = self
            .state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get_mut(&session_id)
        {
            record
                .pull_request_closings
                .retain(|closing| !seen.contains(&closing.activity));
        }
    }

    /// The Commands by which `session_id`'s Agent has finished merging or
    /// closing pull requests, not yet read past.
    pub(crate) fn finished_agent_closings(&self, session_id: SessionId) -> Vec<ActivityId> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .into_iter()
            .flat_map(|record| &record.pull_request_closings)
            .filter(|closing| closing.finished)
            .map(|closing| closing.activity)
            .collect()
    }

    /// Whether `session_id`'s Agent is to be woken to be told what a Watch
    /// found, starting its Provider where none runs.
    pub(crate) fn owes_watch_wake(&self, session_id: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .is_some_and(SessionRecord::owes_watch_wake)
    }

    /// Every Session whose Agent is to be woken to be told what a Watch
    /// found, with how many times in a row that has failed.
    pub(crate) fn sessions_owing_watch_wakes(&self) -> Vec<(SessionId, u32)> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .iter()
            .filter_map(|(session_id, record)| {
                record
                    .pull_request_watches
                    .iter()
                    .filter(|held| held.wakes())
                    .map(|held| held.failed_wakes)
                    .max()
                    .map(|failed| (*session_id, failed))
            })
            .collect()
    }

    /// Takes up that waking `session_id`'s Agent to be told what it is owed
    /// failed, as `why` says. Past [`WAKE_ATTEMPTS`] it is woken no more, and
    /// is told at the head of its next Turn.
    pub(crate) fn watch_wake_failed(&self, session_id: SessionId, why: &str) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return;
        };
        let mut given_up = false;
        let mut failed = false;
        for held in &mut record.pull_request_watches {
            if held.wakes() {
                failed = true;
                held.failed_wakes += 1;
                given_up |= !held.wakes();
            }
        }
        if !failed {
            return;
        }
        if given_up {
            tracing::warn!(
                %session_id,
                "the Session's Agent could not be woken for its pull request after \
                 {WAKE_ATTEMPTS} attempts, and is told at its next Turn: {why}"
            );
        } else {
            tracing::info!(
                %session_id,
                "the Session's Agent could not be woken for its pull request yet: {why}"
            );
        }
        state.sync_pull_request_watches(&self.storage, session_id);
        state.tell_pull_request_watcher(PullRequestWatchNotice::WakeFailed(session_id));
    }
}

impl SessionStoreState {
    /// Has every Session restored say what its pull requests' Watches do, as
    /// stored, and be Monitoring where one holds it, with no history read:
    /// since it last worked, or since the Watch last began to hold, whichever
    /// came later. A Turn a stop left open is read as ended when it last
    /// showed work, as settling it will say.
    pub(super) fn restore_pull_request_watches(&mut self) {
        let now = self.next_timestamp();
        let watching = self
            .sessions
            .iter()
            .filter(|(_, record)| !record.pull_request_watches.is_empty())
            .map(|(session_id, _)| *session_id)
            .collect::<Vec<_>>();
        for session_id in watching {
            let worked_until = self
                .subtree(session_id)
                .into_iter()
                .filter_map(|current| self.sessions.get(&current))
                .flat_map(|record| &record.snapshot.turns)
                .filter_map(|turn| turn.settled_at.or(turn.last_output_at).or(turn.started_at))
                .max();
            let Some(record) = self.sessions.get_mut(&session_id) else {
                continue;
            };
            let mut links = record.snapshot.linked_pull_requests.clone();
            record.dress_links(&mut links, now);
            record.summary.linked_pull_requests.clone_from(&links);
            record.snapshot.linked_pull_requests = links;
            let monitoring_since = record
                .pull_requests_hold_since()
                .filter(|_| record.snapshot.session.working_since.is_none())
                .map(|since| worked_until.map_or(since, |until| until.max(since)));
            record.snapshot.session.monitoring_since = monitoring_since;
            record.summary.session.monitoring_since = monitoring_since;
            let mut watches = record.holding_pull_request_watches().collect::<Vec<_>>();
            watches.sort_by_key(|watch| watch.started_at);
            record.snapshot.watches = watches;
        }
    }

    pub(super) fn tell_pull_request_watcher(&mut self, notice: PullRequestWatchNotice) {
        if let Some(notices) = &self.pull_request_watch_notices
            && notices.send(notice).is_err()
        {
            self.pull_request_watch_notices = None;
        }
    }

    /// Has the links of `session_id` say what their Watches now do, saves
    /// both, and re-derives the Monitoring they hold. A Watch remembering
    /// more with nothing to show for it is saved and announced to nobody.
    pub(super) fn sync_pull_request_watches(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
    ) {
        let Some(record) = self.sessions.get(&session_id) else {
            return;
        };
        let links = record.snapshot.linked_pull_requests.clone();
        if let Err(error) = self.change_pull_request_links(storage, session_id, links) {
            tracing::warn!(%session_id, ?error, "a pull request watch was not recorded");
        }
    }

    pub(super) fn end_pull_request_watches(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
    ) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let mut ended = false;
        for held in &mut record.pull_request_watches {
            ended |= held.end(None) || !held.owed.is_empty();
            held.owed.clear();
        }
        record.pull_request_closings.clear();
        if ended {
            self.sync_pull_request_watches(storage, session_id);
        }
    }

    /// Takes everything the Watches of `session_id` have for its Agent, as
    /// the one Report of it, owed no longer from here.
    pub(super) fn take_watch_report(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
    ) -> Option<Report> {
        let record = self.sessions.get_mut(&session_id)?;
        let mut updates = Vec::new();
        // How often waking it failed stands until there is more to tell, as
        // what is taken may yet be put back.
        for held in &mut record.pull_request_watches {
            updates.append(&mut held.owed);
        }
        if updates.is_empty() {
            return None;
        }
        self.sync_pull_request_watches(storage, session_id);
        Some(PullRequestWatchReport { updates }.into())
    }

    /// Owes `report`, which no Provider took, to `session_id`'s Agent again,
    /// ahead of anything found since: but for what is of a pull request it
    /// links no more.
    pub(super) fn owe_watch_report_again(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        report: PullRequestWatchReport,
    ) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        for update in report.updates.into_iter().rev() {
            if let Some(held) = record.watch_of(&update.pull_request) {
                held.owed.insert(0, update);
            }
        }
        self.sync_pull_request_watches(storage, session_id);
    }

    /// Follows the Commands `changes` began or ended in `session_id` for
    /// those by which its Agent merges or closes a pull request it watches.
    pub(super) fn follow_agent_closings(
        &mut self,
        session_id: SessionId,
        changes: &[SessionChange],
    ) {
        let Some(record) = self
            .sessions
            .get_mut(&session_id)
            .filter(|record| record.watches_pull_requests())
        else {
            return;
        };
        let mut ran = false;
        for change in changes {
            let settled = match change {
                SessionChange::ActivityAdded {
                    activity:
                        Activity::Command {
                            id,
                            command,
                            status,
                            exit_status,
                            ..
                        },
                } => {
                    let Some(closes) = closed_by(command) else {
                        continue;
                    };
                    record.pull_request_closings.push(Closing {
                        activity: *id,
                        closes,
                        finished: false,
                    });
                    Some((*id, *status, *exit_status))
                }
                SessionChange::CommandStatusChanged {
                    activity_id,
                    status,
                    exit_status,
                } => Some((*activity_id, *status, *exit_status)),
                // Nothing a settled Turn left running will say it finished.
                SessionChange::TurnStatusChanged { status, .. } if status.is_terminal() => {
                    record
                        .pull_request_closings
                        .retain(|closing| closing.finished);
                    None
                }
                _ => None,
            };
            let Some((activity, status, exit_status)) = settled else {
                continue;
            };
            if status == ActivityStatus::Active {
                continue;
            }
            let Some(at) = record
                .pull_request_closings
                .iter()
                .position(|closing| closing.activity == activity)
            else {
                continue;
            };
            ran = true;
            // A Provider may say one that failed completed, and leave its
            // exit status to say otherwise.
            if status == ActivityStatus::Completed && exit_status.is_none_or(|code| code == 0) {
                record.pull_request_closings[at].finished = true;
            } else {
                record.pull_request_closings.remove(at);
            }
        }
        if ran {
            self.tell_pull_request_watcher(PullRequestWatchNotice::AgentClosed(session_id));
        }
    }

    /// Follows a Turn of `session_id` settling, where it watches a pull
    /// request.
    pub(super) fn follow_turn_settled(&mut self, session_id: SessionId) {
        let checkout = self
            .sessions
            .get(&session_id)
            .filter(|record| record.watches_pull_requests())
            .and_then(|record| record.summary.session.checkout.clone());
        if let Some(checkout) = checkout {
            self.tell_pull_request_watcher(PullRequestWatchNotice::TurnSettled {
                session_id,
                checkout,
            });
        }
    }
}

/// The Watch Outcomes recording in `turn_id`, which carries `reports`, what
/// of them Watches of pull requests told.
pub(super) fn watch_outcomes(turn_id: TurnId, reports: &[Report]) -> Vec<SessionChange> {
    reports
        .iter()
        .filter_map(|report| match report {
            Report::PullRequestWatch(report) => Some(&report.updates),
            _ => None,
        })
        .flatten()
        .map(|update| SessionChange::ActivityAdded {
            activity: Activity::WatchOutcome {
                id: ActivityId::new(),
                turn_id,
                status: update.outcome(),
                description: format!("Watching pull request #{}", update.pull_request.number),
                summary: Some(update.summary()),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{path::Path, time::Duration};

    use diesel::prelude::*;

    use super::*;
    use crate::{
        forge::pr_watch::Baseline,
        protocol::{
            AgentId, AgentIdentity, AgentSelection, CreateSessionRequest, ExecutionDirectory,
            ForgeKind, InitialPrompt, ModelId, PromptId, ProviderId, PullRequestChecksState,
            PullRequestLinkSource, PullRequestMergeability, PullRequestReviewDecision,
            PullRequestSnapshot,
        },
        provider::ProviderWatchId,
        sessions::{
            DeliveredTurnStatus, ProviderTurnOutcome, ReportContinuation, SettleSessionError,
            StoreOutcome,
        },
        storage::{StorageRepository, StorageWriter},
    };

    fn pull_request(number: u64) -> PullRequestRef {
        PullRequestRef {
            forge: ForgeKind::GitHub,
            host: "github.com".into(),
            repository: "acme/widget".into(),
            number,
        }
    }

    fn link(number: u64) -> SessionPullRequestLink {
        SessionPullRequestLink {
            pull_request: pull_request(number),
            url: None,
            source: PullRequestLinkSource::Manual,
            linked_at: SessionTimestamp(0),
            snapshot: None,
            watch: None,
        }
    }

    fn snapshot(state: PullRequestState) -> PullRequestSnapshot {
        PullRequestSnapshot {
            state,
            is_draft: false,
            title: "Fix it".into(),
            head_branch: "fix".into(),
            base_branch: "main".into(),
            author: None,
            checks_state: PullRequestChecksState::Pending,
            review_decision: PullRequestReviewDecision::None,
            mergeability: PullRequestMergeability::Mergeable,
            additions: 0,
            deletions: 0,
            changed_files: 0,
            updated_at: SessionTimestamp(1),
            synced_at: SessionTimestamp(1),
        }
    }

    /// A store over storage in `data_dir`, as a Server starting there opens
    /// it, with its writer.
    async fn store(data_dir: &Path) -> (StorageWriter, SessionStore) {
        let repository = StorageRepository::open(data_dir)
            .await
            .unwrap()
            .with_idle_flush_delay(Duration::from_millis(1));
        let restored = repository.load_sessions().await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(restored, sink, Vec::new(), Default::default());
        (writer, store)
    }

    /// A Session whose first Turn is done.
    fn idle(store: &SessionStore, directory: &Path) -> SessionId {
        let StoreOutcome::Created(snapshot) = store
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: ExecutionDirectory {
                    path: directory.to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Open a pull request".to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("a fresh Prompt creates a Session");
        };
        let session_id = snapshot.session.id;
        let turn = store
            .deliver_prompt(
                session_id,
                snapshot.prompts[0].id,
                None,
                DeliveredTurnStatus::Active,
            )
            .unwrap()
            .unwrap();
        store
            .finish_provider_turn(
                session_id,
                turn.turn_id,
                ProviderTurnOutcome::Completed {
                    trailing_output: Default::default(),
                },
            )
            .unwrap();
        session_id
    }

    fn watched(
        store: &SessionStore,
        session_id: SessionId,
    ) -> Vec<Option<PullRequestWatchSummary>> {
        store
            .session_summary(session_id)
            .unwrap()
            .linked_pull_requests
            .iter()
            .map(|link| link.watch)
            .collect()
    }

    fn monitoring(store: &SessionStore, session_id: SessionId) -> Option<SessionTimestamp> {
        store
            .session_summary(session_id)
            .unwrap()
            .session
            .monitoring_since
    }

    fn target(store: &SessionStore, number: u64) -> WatchedTarget {
        store
            .watched_pull_requests()
            .into_iter()
            .find(|target| target.pull_request.number == number)
            .expect("it is watched")
    }

    /// What a look at `target`'s pull request found: its checks `pending`,
    /// and `update` for its Agent.
    fn found(
        target: &WatchedTarget,
        pending: bool,
        update: Option<PullRequestWatchUpdate>,
    ) -> WatchFinding {
        let mut next = target.watch.clone();
        next.checks_pending = Some(pending);
        next.awaiting_baseline = None;
        WatchFinding {
            pull_request: target.pull_request.clone(),
            watch: target.watch.clone(),
            checked_at: SessionTimestamp(target.watch.started_at.0 + 1),
            outcome: WatchOutcome::GoesOn(Box::new(next)),
            update,
        }
    }

    fn ended(target: &WatchedTarget, update: PullRequestWatchUpdate) -> WatchFinding {
        WatchFinding {
            outcome: WatchOutcome::Ends(None),
            ..found(target, false, Some(update))
        }
    }

    fn agent() -> AgentIdentity {
        AgentIdentity {
            agent: AgentId::new("agent"),
            selection: AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("model"),
                options: Vec::new(),
            },
        }
    }

    fn changes(update: &PullRequestWatchUpdate) -> String {
        update.summary()
    }

    #[tokio::test]
    async fn what_was_found_for_a_watch_since_changed_leaves_it_as_it_stands() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        store
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        let closed = || PullRequestWatchUpdate::closed(pull_request(7));
        // Stopped while its pull request was read.
        let read = target(&store, 7);
        store
            .unwatch_pull_request(session_id, &pull_request(7))
            .unwrap();
        assert!(!store.record_watch_findings(session_id, vec![ended(&read, closed())]));
        assert_eq!(watched(&store, session_id), [None]);
        // Stopped and started again: the look was for the one before.
        store
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        assert!(!store.record_watch_findings(session_id, vec![ended(&read, closed())]));
        assert!(watched(&store, session_id)[0].unwrap().holding);

        // Told to wait for the merge while it was read.
        let read = target(&store, 7);
        store
            .watch_pull_request(
                session_id,
                link(7),
                Some(PullRequestWatchUntil::Merged),
                false,
            )
            .unwrap();
        store.record_watch_findings(session_id, vec![found(&read, false, None)]);
        let watch = watched(&store, session_id)[0].unwrap();
        assert_eq!(watch.until, PullRequestWatchUntil::Merged);
        assert_eq!((watch.checks_pending, watch.holding), (Some(false), true));
        // Each wait is counted from when it began: for the merge, and for the
        // checks of a head pushed while that goes on.
        let waited = monitoring(&store, session_id).unwrap();
        assert!(waited > watch.started_at);
        store.record_watch_findings(session_id, vec![found(&target(&store, 7), true, None)]);
        assert!(monitoring(&store, session_id).unwrap() > waited);

        // Pushed while it was read: what it says of the checks is the last
        // head's.
        let read = target(&store, 7);
        {
            let mut state = store.state.lock().unwrap();
            let record = state.sessions.get_mut(&session_id).unwrap();
            record
                .watch_of(&pull_request(7))
                .unwrap()
                .active
                .as_mut()
                .unwrap()
                .checks_pending = None;
        }
        store.record_watch_findings(session_id, vec![found(&read, true, None)]);
        assert_eq!(target(&store, 7).watch.checks_pending, None);
        writer.shutdown().await.unwrap();
    }

    /// No Watch of a pull request is the Provider's: none is lost with its
    /// process, none keeps it or the Session's history held, and none is work
    /// anybody awaiting the Session's own is still owed.
    #[tokio::test]
    async fn a_watch_the_server_runs_is_no_work_of_the_providers() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        store
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        let since = monitoring(&store, session_id);
        assert!(since.is_some());
        assert!(store.live_watches(session_id).is_empty());
        assert!(store.provider_may_stop_idle(session_id));
        {
            let state = store.state.lock().unwrap();
            assert!(state.own_watches(session_id).is_empty());
            let told = state.subtree_watches(session_id);
            assert_eq!(told.len(), 1);
            assert_eq!(told[0].kind, WatchKind::PullRequest);
            assert_eq!(told[0].description, "Watching pull request #7");
            assert_eq!(Some(told[0].started_at), since);
        }
        // One of the Provider's beside it holds the process, and goes with
        // it, leaving the Session as it was.
        store
            .start_watch(session_id, ProviderWatchId::new("build"), "build".into())
            .unwrap();
        assert!(!store.provider_may_stop_idle(session_id));
        assert_eq!(store.snapshot(session_id).unwrap().watches.len(), 2);
        store.lose_watches(session_id);
        assert_eq!(monitoring(&store, session_id), since);
        assert!(store.provider_may_stop_idle(session_id));

        // Set aside, it waits on nothing.
        store.settle(session_id, true).unwrap();
        assert_eq!(watched(&store, session_id), [None]);
        assert_eq!(monitoring(&store, session_id), None);
        assert_eq!(
            store.settle(SessionId::new(), true),
            Err(SettleSessionError::SessionNotFound)
        );
        writer.shutdown().await.unwrap();
    }

    /// What is owed an Agent, and how often waking it has failed, outlives a
    /// restart with no history read, until a Turn takes it.
    #[tokio::test]
    async fn what_a_watch_found_is_owed_through_a_restart_until_a_turn_takes_it() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, first) = store(data_dir.path()).await;
        let session_id = idle(&first, origin.path());
        for number in [7, 8] {
            first
                .watch_pull_request(session_id, link(number), None, false)
                .unwrap();
        }
        let merged = PullRequestWatchUpdate::merged(pull_request(7), None);
        let closed = PullRequestWatchUpdate::closed(pull_request(8));
        assert!(first.record_watch_findings(
            session_id,
            vec![
                ended(&target(&first, 7), merged.clone()),
                ended(&target(&first, 8), closed.clone()),
            ],
        ));
        first.watch_wake_failed(session_id, "no such file");
        let since = monitoring(&first, session_id);
        assert!(since.is_some(), "a merge yet to be told holds it");
        writer.shutdown().await.unwrap();
        drop(first);

        let (writer, second) = store(data_dir.path()).await;
        assert_eq!(monitoring(&second, session_id), since);
        assert_eq!(watched(&second, session_id), [None, None]);
        assert_eq!(second.sessions_owing_watch_wakes(), [(session_id, 1)]);
        // Two more, the last with the history still in storage, and it waits
        // for the next Turn, holding nothing.
        second.watch_wake_failed(session_id, "no such file");
        second.watch_wake_failed(session_id, "no such file");
        assert!(!second.owes_watch_wake(session_id));
        assert_eq!(monitoring(&second, session_id), None);
        writer.shutdown().await.unwrap();
        drop(second);

        let (writer, third) = store(data_dir.path()).await;
        assert!(third.sessions_owing_watch_wakes().is_empty());
        third.hydrate(session_id).await.unwrap();
        let directory = third.session(session_id).unwrap().execution_directory.path;
        let Ok(ReportContinuation::Began(turn_id, reports)) =
            third.begin_report_continuation(session_id, agent(), &directory)
        else {
            panic!("what is owed begins a Continuation");
        };
        let whole = Report::from(PullRequestWatchReport {
            updates: vec![merged.clone(), closed.clone()],
        });
        assert_eq!(reports, std::slice::from_ref(&whole));
        let outcomes = third
            .snapshot(session_id)
            .unwrap()
            .activities
            .into_iter()
            .map(|activity| match activity {
                Activity::WatchOutcome {
                    turn_id, summary, ..
                } => (turn_id, summary.unwrap()),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            outcomes,
            [(turn_id, changes(&merged)), (turn_id, changes(&closed))]
        );
        assert!(third.take_held_reports(session_id).is_empty());
        // Its Provider never took it, so it is owed still, but for what is of
        // a pull request since unlinked.
        third
            .unlink_pull_request(session_id, &pull_request(8))
            .unwrap();
        third.hold_reports_again(session_id, reports);
        assert_eq!(
            third.take_held_reports(session_id),
            [Report::from(PullRequestWatchReport {
                updates: vec![merged]
            })]
        );
        writer.shutdown().await.unwrap();
    }

    /// A restarted Server counts Monitoring from when the Session last worked
    /// where that came later, and a Watch begun again goes on from what the
    /// last one remembered.
    #[tokio::test]
    async fn what_a_watch_remembers_is_stored_with_its_link() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, first) = store(data_dir.path()).await;
        let session_id = idle(&first, origin.path());
        first
            .watch_pull_request(session_id, link(7), None, true)
            .unwrap();
        let mut told = found(&target(&first, 7), true, None);
        if let WatchOutcome::GoesOn(next) = &mut told.outcome {
            next.failed_checks = vec!["lint".into()];
        }
        first.record_watch_findings(session_id, vec![told]);
        let watch = target(&first, 7).watch;
        let summary = watched(&first, session_id);
        let since = monitoring(&first, session_id);
        writer.shutdown().await.unwrap();
        drop(first);

        let (writer, second) = store(data_dir.path()).await;
        assert_eq!(target(&second, 7).watch, watch);
        assert_eq!(watched(&second, session_id), summary);
        assert_eq!(monitoring(&second, session_id), since);
        // Moved with no history read, and again once it is.
        second.record_watch_findings(session_id, vec![found(&target(&second, 7), false, None)]);
        assert_eq!(monitoring(&second, session_id), None);
        second.hydrate(session_id).await.unwrap();
        assert_eq!(target(&second, 7).watch.checks_pending, Some(false));
        assert!(!watched(&second, session_id)[0].unwrap().holding);
        second.end_pull_request_watches(session_id);
        second
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        let again = target(&second, 7).watch;
        assert!(again.started_at > watch.started_at);
        assert_eq!(again.failed_checks, ["lint"]);
        assert_eq!(again.awaiting_baseline, None::<Baseline>);
        // Unlinked, it goes, and what it remembered with it.
        second
            .unlink_pull_request(session_id, &pull_request(7))
            .unwrap();
        assert!(second.watched_pull_requests().is_empty());
        writer.shutdown().await.unwrap();
        drop(second);

        let (writer, third) = store(data_dir.path()).await;
        assert!(third.watched_pull_requests().is_empty());
        third
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        assert!(target(&third, 7).watch.failed_checks.is_empty());
        third.hydrate(session_id).await.unwrap();
        third.delete(session_id).unwrap();
        writer.shutdown().await.unwrap();
        drop(third);
        let mut connection = diesel::SqliteConnection::establish(
            data_dir.path().join("shaman.db").to_str().unwrap(),
        )
        .unwrap();
        let rows = diesel::dsl::sql::<diesel::sql_types::BigInt>(
            "SELECT (SELECT COUNT(*) FROM session_pr_watches) \
             + (SELECT COUNT(*) FROM session_pr_links)",
        )
        .get_result::<i64>(&mut connection)
        .unwrap();
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    async fn a_pull_request_seen_to_end_or_pushed_is_to_be_read_at_once() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        let mut notices = store.hear_pull_request_watches();
        let mut read = || match notices.try_recv() {
            Ok(PullRequestWatchNotice::Read(pull_request)) => Some(pull_request.number),
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        };
        store
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        assert_eq!(read(), Some(7), "its baseline is read now");
        // Watched again, it only goes on.
        store
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        assert_eq!(read(), None);
        let seen = |state| {
            store.record_pull_request_snapshot(&pull_request(7), None, &snapshot(state));
        };
        seen(PullRequestState::Open);
        assert_eq!(read(), None);
        store.record_watch_findings(session_id, vec![found(&target(&store, 7), false, None)]);
        assert_eq!(monitoring(&store, session_id), None);
        // Seen merged, it holds until that is told.
        seen(PullRequestState::Merged);
        assert_eq!(read(), Some(7));
        assert!(target(&store, 7).merged);
        assert!(monitoring(&store, session_id).is_some());
        seen(PullRequestState::Open);

        let repository = RepositoryId("widget".into());
        {
            let mut state = store.state.lock().unwrap();
            let record = state.sessions.get_mut(&session_id).unwrap();
            record.summary.session.checkout = Some(CheckoutAssociation {
                recovery_revision: None,
                reclaim: None,
                id: crate::protocol::CheckoutId::from_root(&repository, origin.path()),
                repository: repository.clone(),
                root: origin.path().to_owned(),
                kind: crate::protocol::CheckoutKind::Linked,
            });
            record.snapshot.session.checkout = record.summary.session.checkout.clone();
        }
        store.branch_pushed(&repository, "other");
        store.branch_pushed(&RepositoryId("elsewhere".into()), "fix");
        assert_eq!(read(), None);
        let started_at = target(&store, 7).watch.started_at;
        store.branch_pushed(&repository, "fix");
        assert_eq!(read(), Some(7));
        let pushed = watched(&store, session_id)[0].unwrap();
        assert_eq!((pushed.checks_pending, pushed.holding), (None, true));
        assert!(monitoring(&store, session_id).unwrap() > started_at);
        writer.shutdown().await.unwrap();
    }

    /// Reading its pull requests is no use of a Session, so one that watches
    /// some is let go of as any is.
    #[tokio::test]
    async fn what_is_read_of_a_pull_request_keeps_no_history_held() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        let used_at = || {
            let state = store.state.lock().unwrap();
            state.sessions[&session_id].used_at
        };
        let before = used_at();
        store
            .watch_pull_request(session_id, link(7), None, false)
            .unwrap();
        for pending in [true, false, true] {
            store.record_watch_findings(session_id, vec![found(&target(&store, 7), pending, None)]);
        }
        assert_eq!(used_at(), before);
        // Asked of again with nothing new, it says so only every so often.
        let mut feed = store.subscribe(session_id).unwrap().updates;
        let at = |minutes: u64| WatchFinding {
            checked_at: SessionTimestamp(target(&store, 7).watch.started_at.0 + minutes * 60_000),
            outcome: WatchOutcome::Unmoved,
            ..found(&target(&store, 7), true, None)
        };
        store.record_watch_findings(session_id, vec![at(2)]);
        assert!(feed.try_recv().is_err());
        store.record_watch_findings(session_id, vec![at(11)]);
        assert!(feed.try_recv().is_ok());
        writer.shutdown().await.unwrap();
    }
}
