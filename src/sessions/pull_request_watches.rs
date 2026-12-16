//! The Watches of the pull requests a Session links (ADR-0111): which follow
//! them, how long each holds its Session Monitoring, what each remembers, and
//! what its Agent has yet to be told of what they found.
//!
//! The Server runs them, so they are kept with the links they follow rather
//! than among the Watches a Provider runs: no Provider process is held open
//! for one, none is lost with one, and each is stored, so a restarted Server
//! says at once which Sessions are Monitoring. What polls the Forge lives
//! outside this store ([`SessionStore::hear_server_watches`] tells it
//! what is to be looked at now); all it finds lands here, in the one lock
//! under which a person or an Agent stops a Watch, so whichever came last
//! stands.
//!
//! What a Watch finds for its Agent is owed it from here until a Provider has
//! taken it, through any restart: it heads the Session's next Turn, whatever
//! begins that, or steers the one at work, and once the Provider has it the
//! Turn says so in a Watch Outcome. It stays stored while a Provider is being
//! handed it, so a Server that dies there tells it again rather than never;
//! and whatever stops the Watch meanwhile takes back what it had to say.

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
    PastCeiling, PullRequestLinkError, SessionRecord, SessionStore, SessionStoreState,
    posture::Asker, pull_request_links::with_link,
};

/// Why a Session was not set watching a pull request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WatchRefused {
    Link(PullRequestLinkError),
    /// The Peer asking is held to a Posture Ceiling the Session works past:
    /// what the Watch finds would begin Turns of it there (ADR-0107).
    PastCeiling(PastCeiling),
}

impl From<PullRequestLinkError> for WatchRefused {
    fn from(error: PullRequestLinkError) -> Self {
        Self::Link(error)
    }
}

/// How many times in a row waking an Agent may fail before what it was to be
/// told waits for its Session's next Turn instead.
pub(crate) const WAKE_ATTEMPTS: u32 = 3;
/// The most updates of one pull request an Agent is owed apart: past it the
/// oldest are told as one.
const OWED_UPDATES: usize = 5;
/// How much later a Forge must have answered for that alone to be told, and
/// stored: a Watch is polled far more often than anything comes of it.
const CHECKED_AT_STEP_MS: u64 = 10 * 60 * 1000;

/// Events the server watcher handles between sweeps.
#[derive(Clone, Debug)]
pub(crate) enum ServerWatchNotice {
    /// Read this one now: a Watch of it started, its branch was pushed, or it
    /// was seen to have ended.
    Read(PullRequestRef),
    /// Reconsider search deadlines and any news found during registration.
    WorkflowStarted,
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

/// A merge or close of a pull request a Session's Agent makes itself, which it
/// is not woken to hear of: from when it begins until the pull request has
/// been read past it, so whichever look first finds it ended says nothing.
#[derive(Debug)]
pub(super) struct Closing {
    by: ClosingBy,
    closes: ClosedPullRequests,
    /// Whether it has finished, having done so as far as it says.
    finished: bool,
}

/// What an Agent merges or closes a pull request by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClosingBy {
    /// A Command its Provider ran.
    Command(ActivityId),
    /// A Tool of the Broker's, by a number of its own.
    Tool(u64),
}

/// Whether `update`, of a Watch that `ends` with it, tells the Agent only of
/// what one of `closings` did: a merge or a close it made itself. One it left
/// the host to make later, by `--auto`, is made by none that still stands.
fn tells_of_its_own_act(closings: &[Closing], update: &PullRequestWatchUpdate) -> bool {
    update.tells_of_an_end()
        && closings
            .iter()
            .any(|closing| closing.closes.includes(&update.pull_request))
}

/// A Tool of the Broker's merging or closing a pull request for a Session's
/// Agent, from before the host is asked: see
/// [`SessionStore::agent_closes_pull_request`].
#[must_use = "dropped, the pull request was neither merged nor closed"]
pub(crate) struct AgentClosing {
    sessions: SessionStore,
    session_id: SessionId,
    pull_request: PullRequestRef,
    by: ClosingBy,
}

impl AgentClosing {
    /// The host has merged or closed it: its Watch ends here, with nothing
    /// told of it.
    pub(crate) fn done(self) {
        let mut state = self
            .sessions
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let ended = state
            .sessions
            .get_mut(&self.session_id)
            .and_then(|record| record.watch_of(&self.pull_request))
            .is_some_and(StoredPullRequestWatch::stop);
        if ended {
            state.sync_server_watches(&self.sessions.storage, self.session_id);
        }
    }
}

impl Drop for AgentClosing {
    fn drop(&mut self) {
        self.sessions
            .forget_agent_closings(self.session_id, &[self.by]);
    }
}

/// One Watch following a pull request now, as it stood when asked of.
#[derive(Clone, Debug)]
pub(crate) struct WatchedTarget {
    pub(crate) session_id: SessionId,
    pub(crate) pull_request: PullRequestRef,
    pub(crate) watch: PullRequestWatch,
    /// The branch its head is, and the one it is to merge into, as last read.
    pub(crate) head_branch: Option<String>,
    pub(crate) base_branch: Option<String>,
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
            || (self.delivery.wakes()
                && self
                    .delivery
                    .owed
                    .iter()
                    .any(PullRequestWatchUpdate::tells_of_a_merge))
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

    /// Ends whatever follows the pull request and takes back all it had still
    /// to say, a Provider being handed that now or not. Answers whether there
    /// was anything to stop.
    fn stop(&mut self) -> bool {
        let owed = !self.delivery.owed.is_empty();
        self.delivery.owed.clear();
        self.delivery.handed = 0;
        self.end(None) || owed
    }

    fn owe(&mut self, update: PullRequestWatchUpdate) {
        self.delivery.push(update);
        self.condense();
    }

    /// Has the Agent owed no more updates apart than it is told of at once:
    /// what was said on the pull request is told together, and then the
    /// oldest with what came next. Nothing is let go of but the checks of a
    /// commit since pushed over, and nothing a Provider is being handed is
    /// moved.
    fn condense(&mut self) {
        let waiting = self.delivery.handed;
        let newest = self.delivery.owed.len().saturating_sub(1);
        if newest > waiting
            && self.delivery.owed[newest].tells_of_comments_alone()
            && let Some(earlier) =
                (waiting..newest).find(|at| self.delivery.owed[*at].tells_of_comments_alone())
        {
            let earlier = self.delivery.owed.remove(earlier);
            let newest = self.delivery.owed.len() - 1;
            self.delivery.owed[newest].follow(earlier);
        }
        while self.delivery.owed.len() - waiting > OWED_UPDATES {
            let Some(at) = (waiting + 1..self.delivery.owed.len())
                .find(|at| self.delivery.owed[*at].goes_on_from(&self.delivery.owed[*at - 1]))
            else {
                return;
            };
            let earlier = self.delivery.owed.remove(at - 1);
            self.delivery.owed[at - 1].follow(earlier);
        }
    }
}

impl SessionRecord {
    fn watch_of(&mut self, pull_request: &PullRequestRef) -> Option<&mut StoredPullRequestWatch> {
        self.server_watches
            .pull_requests
            .iter_mut()
            .find(|watch| watch.pull_request.same_as(pull_request))
    }

    /// Whether any pull request it links is being watched.
    fn watches_pull_requests(&self) -> bool {
        self.server_watches
            .pull_requests
            .iter()
            .any(|watch| watch.active.is_some())
    }

    /// Whether its Agent is to be woken to be told what a Watch found.
    pub(super) fn owes_watch_wake(&self) -> bool {
        self.server_watches
            .pull_requests
            .iter()
            .any(|held| held.delivery.wakes())
            || self
                .server_watches
                .workflows
                .iter()
                .any(|held| held.delivery.wakes())
    }

    /// Whether its Agent has yet to be told anything a Watch found.
    pub(super) fn owes_watch_updates(&self) -> bool {
        self.server_watches
            .pull_requests
            .iter()
            .any(|watch| !watch.delivery.owed.is_empty())
            || self
                .server_watches
                .workflows
                .iter()
                .any(|held| !held.delivery.owed.is_empty())
    }

    /// When the earliest server watch still holding this session began to hold it.
    pub(super) fn server_watches_hold_since(&self) -> Option<SessionTimestamp> {
        self.server_watches
            .pull_requests
            .iter()
            .filter_map(|watch| watch.holding_since)
            .chain(
                self.server_watches
                    .workflows
                    .iter()
                    .filter(|w| !w.ended)
                    .map(|w| w.summary.started_at),
            )
            .min()
    }

    /// Server watches holding this session in Monitoring.
    pub(super) fn holding_server_watches(&self) -> impl Iterator<Item = WatchSummary> {
        self.server_watches
            .pull_requests
            .iter()
            .filter_map(|watch| {
                Some(WatchSummary {
                    description: format!("Watching pull request #{}", watch.pull_request.number),
                    started_at: watch.holding_since?,
                    kind: WatchKind::PullRequest,
                })
            })
            .chain(
                self.server_watches
                    .workflows
                    .iter()
                    .filter_map(|w| w.holding()),
            )
    }

    /// Dresses `links`, about to be every pull request it links, in their
    /// Watches as they stand at `now`, letting go of any of a pull request
    /// linked no more.
    pub(super) fn dress_links(
        &mut self,
        links: &mut [SessionPullRequestLink],
        now: SessionTimestamp,
    ) {
        self.server_watches.pull_requests.retain(|watch| {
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
                holding_since: held.holding_since,
                last_checked_at: held.last_checked_at,
            });
        }
    }
}

impl SessionStore {
    /// Replace the channel for events between sweeps.
    pub(crate) fn hear_server_watches(
        &self,
    ) -> tokio::sync::mpsc::UnboundedReceiver<ServerWatchNotice> {
        let (notices, heard) = tokio::sync::mpsc::unbounded_channel();
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .server_watch_notices = Some(notices);
        heard
    }

    /// Has `session_id` watch the pull request `link` names, linking it first
    /// where it is not: until `until` says, or until its checks finish where
    /// that goes unsaid. One watched already goes on as it was but for
    /// `until`. `checks_running` is whether checks were just seen running,
    /// so what they come to is told however soon it is. Answers every link
    /// the Session has after.
    ///
    /// What a Watch finds wakes the Session's Agent to a Turn under the
    /// Session's own posture, so a Watch the Peer `peer` asks for is judged as
    /// its Prompt would be: refused while the Session works past the Peer's
    /// Posture Ceiling, and otherwise the Peer's words are the Session's from
    /// then on (ADR-0107).
    pub(crate) fn watch_pull_request(
        &self,
        session_id: SessionId,
        mut link: SessionPullRequestLink,
        until: Option<PullRequestWatchUntil>,
        checks_running: bool,
        peer: Option<&str>,
    ) -> Result<Vec<SessionPullRequestLink>, WatchRefused> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .refuse_work_past_ceiling(session_id, peer.map(Asker::Peer), &self.settings)
            .map_err(WatchRefused::PastCeiling)?;
        let now = state.next_timestamp();
        link.linked_at = now;
        let pull_request = link
            .pull_request
            .normalized()
            .ok_or(PullRequestLinkError::InvalidPullRequest)?;
        let links = with_link(state.linked_pull_requests(session_id)?, link)?;
        state.note_heard(session_id, peer);
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return Err(PullRequestLinkError::Storage.into());
        };
        let before = record.server_watches.pull_requests.clone();
        if record.watch_of(&pull_request).is_none() {
            record
                .server_watches
                .pull_requests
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
                held.delivery.owed.clear();
                held.delivery.handed = 0;
                held.delivery.failed_wakes = 0;
            }
        }
        let links = state.change_watched_links(&self.storage, session_id, links, before)?;
        if starts {
            state.tell_server_watcher(ServerWatchNotice::Read(pull_request));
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
        state.stop_link_watch(&self.storage, session_id, pull_request)
    }

    /// Stops every Watch of a pull request `session_id` has, its Agent told
    /// nothing more of any: what interrupting a Session that is Monitoring
    /// does, and what becomes of them where its Provider cannot be woken.
    pub(crate) fn end_server_watches(&self, session_id: SessionId) {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .end_server_watches(&self.storage, session_id);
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
                    && record.server_watches_hold_since().is_none()
                    && !record.owes_watch_wake()
                    && auto_settle.settles(
                        &SessionListItem::Readable(Box::new(record.summary.clone())),
                        now,
                    )
            })
            .map(|(session_id, _)| *session_id)
            .collect::<Vec<_>>();
        for session_id in abandoned {
            state.end_server_watches(&self.storage, session_id);
        }
    }

    /// Ends the Watches of every Session whose work may read GitHub no longer,
    /// a Peer whose work it is having lost `forge:read` or been removed, and
    /// tells the user so in it (ADR-0114). Until it is ended, no such Watch is
    /// read ([`Self::watched_pull_requests`]).
    pub(crate) fn end_unreadable_server_watches(&self) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let unreadable = state
            .sessions
            .iter()
            .filter(|(_, record)| {
                record.watches_pull_requests() || !record.server_watches.workflows.is_empty()
            })
            .map(|(session_id, record)| {
                let watched = record
                    .server_watches
                    .pull_requests
                    .iter()
                    .filter(|held| held.active.is_some())
                    .map(|held| {
                        format!(
                            "{}#{}",
                            held.pull_request.repository, held.pull_request.number
                        )
                    })
                    .chain(
                        record
                            .server_watches
                            .workflows
                            .iter()
                            .map(|w| w.summary.description.clone()),
                    )
                    .collect::<Vec<_>>();
                (*session_id, watched)
            })
            .filter(|(session_id, _)| !state.peers_read(*session_id))
            .collect::<Vec<_>>();
        for (session_id, watched) in unreadable {
            state.end_server_watches(&self.storage, session_id);
            let notice = format!(
                "Shaman stopped watching {}: this is work for a device paired with this server, \
                 which may no longer read GitHub here.",
                watched.join(" and ")
            );
            self.tell_under_lock(&mut state, session_id, notice);
        }
    }

    /// Every Watch following a pull request now, whether or not its Session's
    /// history is held: but for one of work that may read GitHub no longer,
    /// which is read no more.
    pub(crate) fn watched_pull_requests(&self) -> Vec<WatchedTarget> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut targets = state
            .sessions
            .iter()
            .filter(|(session_id, _)| state.peers_read(**session_id))
            .flat_map(|(session_id, record)| {
                record
                    .server_watches
                    .pull_requests
                    .iter()
                    .filter_map(|held| {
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
                            base_branch: snapshot.map(|snapshot| snapshot.base_branch.clone()),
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
            // The Agent needs no telling of what it did itself.
            let update = finding
                .update
                .filter(|update| !tells_of_its_own_act(&record.pull_request_closings, update));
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
                && update.is_none()
                && held.last_checked_at.is_some_and(|before| {
                    finding.checked_at.0.saturating_sub(before.0) < CHECKED_AT_STEP_MS
                })
            {
                continue;
            }
            landed = true;
            held.last_checked_at = Some(finding.checked_at);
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
            if let Some(update) = update {
                held.owe(update);
                owes = true;
            }
        }
        if landed {
            state.sync_server_watches(&self.storage, session_id);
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
            for held in &mut record.server_watches.pull_requests {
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
            state.sync_server_watches(&self.storage, session_id);
            state.tell_server_watcher(ServerWatchNotice::Read(pull_request));
        }
    }

    /// Takes up that checks of `pull_request` were just asked to run again:
    /// every Watch of it waits for what they come to from here, and it is
    /// read now. What was told of them as failed stands, so a host yet to
    /// say that they run wakes no one to hear of it again.
    pub(crate) fn checks_run_again(&self, pull_request: &PullRequestRef) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let mut watched = Vec::new();
        for (session_id, record) in &mut state.sessions {
            for held in &mut record.server_watches.pull_requests {
                if !held.pull_request.same_as(pull_request) {
                    continue;
                }
                let Some(watch) = &mut held.active else {
                    continue;
                };
                if watch.checks_pending == Some(false) {
                    held.holding_since = None;
                }
                watch.checks_pending = None;
                watched.push(*session_id);
            }
        }
        for session_id in &watched {
            state.sync_server_watches(&self.storage, *session_id);
        }
        if !watched.is_empty() {
            state.tell_server_watcher(ServerWatchNotice::Read(pull_request.clone()));
        }
    }

    /// Lets go of what `session_id`'s Agent had finished merging or closing
    /// by `seen`, now that each was read past it: whatever ends from here, a
    /// merge it left to land by itself among them, is news.
    pub(crate) fn forget_agent_closings(&self, session_id: SessionId, seen: &[ClosingBy]) {
        if let Some(record) = self
            .state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get_mut(&session_id)
        {
            record
                .pull_request_closings
                .retain(|closing| !seen.contains(&closing.by));
        }
    }

    /// Takes up that `session_id`'s Agent is about to merge or close
    /// `pull_request` itself, through a Tool of the Broker's: what a Tool
    /// calls before it asks the host, saying it is [`AgentClosing::done`] once
    /// the host has — or may have, where its answer was lost — and dropping it
    /// where the host would not. The Agent is
    /// not woken to hear of it, however soon the poller sees it. A merge the
    /// host is left to make once it can (`auto`) is not the Agent's to have
    /// seen, so a Tool asking for one calls nothing here.
    pub(crate) fn agent_closes_pull_request(
        &self,
        session_id: SessionId,
        pull_request: &PullRequestRef,
    ) -> AgentClosing {
        static TOOLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let by = ClosingBy::Tool(TOOLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        if let Some(record) = self
            .state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get_mut(&session_id)
        {
            record.pull_request_closings.push(Closing {
                by,
                closes: ClosedPullRequests::This(pull_request.clone()),
                finished: false,
            });
        }
        AgentClosing {
            sessions: self.clone(),
            session_id,
            pull_request: pull_request.clone(),
            by,
        }
    }

    /// The Commands by which `session_id`'s Agent has finished merging or
    /// closing pull requests, not yet read past.
    pub(crate) fn finished_agent_closings(&self, session_id: SessionId) -> Vec<ClosingBy> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .sessions
            .get(&session_id)
            .into_iter()
            .flat_map(|record| &record.pull_request_closings)
            .filter(|closing| closing.finished)
            .map(|closing| closing.by)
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
                    .server_watches
                    .pull_requests
                    .iter()
                    .filter(|held| held.delivery.wakes())
                    .map(|held| held.delivery.failed_wakes)
                    .chain(
                        record
                            .server_watches
                            .workflows
                            .iter()
                            .filter(|held| held.delivery.wakes())
                            .map(|held| held.delivery.failed_wakes),
                    )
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
        let watches = &mut record.server_watches;
        for attempts in watches
            .pull_requests
            .iter_mut()
            .filter(|w| w.delivery.wakes())
            .map(|w| &mut w.delivery.failed_wakes)
            .chain(
                watches
                    .workflows
                    .iter_mut()
                    .filter(|w| w.delivery.wakes())
                    .map(|w| &mut w.delivery.failed_wakes),
            )
        {
            failed = true;
            *attempts += 1;
            given_up |= *attempts >= WAKE_ATTEMPTS;
        }
        if !failed {
            return;
        }
        if given_up {
            tracing::warn!(
                %session_id,
                "the Session's Agent could not be woken for its watch after \
                 {WAKE_ATTEMPTS} attempts, and is told at its next Turn: {why}"
            );
        } else {
            tracing::info!(
                %session_id,
                "the Session's Agent could not be woken for its watch yet: {why}"
            );
        }
        state.sync_server_watches(&self.storage, session_id);
        state.tell_server_watcher(ServerWatchNotice::WakeFailed(session_id));
    }
}

impl SessionStoreState {
    pub(super) fn stop_link_watch(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        pull_request: &PullRequestRef,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let links = self.linked_pull_requests(session_id)?;
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return Ok(links);
        };
        let before = record.server_watches.pull_requests.clone();
        if !record
            .watch_of(pull_request)
            .is_some_and(StoredPullRequestWatch::stop)
        {
            return Ok(links);
        }
        self.change_watched_links(storage, session_id, links, before)
    }

    /// Has every Session restored say what its server watches do, as
    /// stored, and be Monitoring where one holds it, with no history read:
    /// since it last worked, or since the Watch last began to hold, whichever
    /// came later. A Turn a stop left open is read as ended when it last
    /// showed work, as settling it will say.
    pub(super) fn restore_server_watches(&mut self) {
        let now = self.next_timestamp();
        let watching = self
            .sessions
            .iter()
            .filter(|(_, record)| {
                !record.server_watches.pull_requests.is_empty()
                    || !record.server_watches.workflows.is_empty()
            })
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
                .server_watches_hold_since()
                .filter(|_| record.snapshot.session.working_since.is_none())
                .map(|since| worked_until.map_or(since, |until| until.max(since)));
            record.snapshot.session.monitoring_since = monitoring_since;
            record.summary.session.monitoring_since = monitoring_since;
            let mut watches = record.holding_server_watches().collect::<Vec<_>>();
            watches.sort_by_key(|watch| watch.started_at);
            record.snapshot.watches = watches;
        }
    }

    pub(super) fn tell_server_watcher(&mut self, notice: ServerWatchNotice) {
        if let Some(notices) = &self.server_watch_notices
            && notices.send(notice).is_err()
        {
            self.server_watch_notices = None;
        }
    }

    /// Has the links of `session_id` say what their Watches now do, saves
    /// both, and re-derives the Monitoring they hold. A Watch remembering
    /// more with nothing to show for it is saved and announced to nobody.
    pub(super) fn sync_server_watches(&mut self, storage: &StorageSink, session_id: SessionId) {
        let Some(record) = self.sessions.get(&session_id) else {
            return;
        };
        let links = record.snapshot.linked_pull_requests.clone();
        if let Err(error) = self.change_pull_request_links(storage, session_id, links) {
            tracing::warn!(%session_id, ?error, "a server watch was not recorded");
        }
    }

    /// Has `session_id` link `links` with its Watches as they now stand, or,
    /// where that cannot be recorded, leaves both as they were, its Watches
    /// `before`.
    fn change_watched_links(
        &mut self,
        storage: &StorageSink,
        session_id: SessionId,
        links: Vec<SessionPullRequestLink>,
        before: Vec<StoredPullRequestWatch>,
    ) -> Result<Vec<SessionPullRequestLink>, PullRequestLinkError> {
        let changed = self.change_pull_request_links(storage, session_id, links);
        if changed.is_err()
            && let Some(record) = self.sessions.get_mut(&session_id)
        {
            record.server_watches.pull_requests = before;
        }
        changed
    }

    pub(super) fn end_server_watches(&mut self, storage: &StorageSink, session_id: SessionId) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let mut ended = !record.server_watches.workflows.is_empty();
        record.server_watches.workflows.clear();
        for held in &mut record.server_watches.pull_requests {
            ended |= held.stop();
        }
        record.pull_request_closings.clear();
        if ended {
            self.sync_server_watches(storage, session_id);
        }
    }

    /// Everything the server watches of `session_id` have for its agent,
    /// grouped into one report per kind. All of it is owed
    /// still, until [`Self::watch_report_taken`] or
    /// [`Self::watch_report_refused`] says what came of that; asked again
    /// with neither said, the handing over came to nothing anyone saw, and it
    /// is handed over again.
    pub(super) fn hand_over_watch_report(&mut self, session_id: SessionId) -> Vec<Report> {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return vec![];
        };
        let mut updates = Vec::new();
        for held in &mut record.server_watches.pull_requests {
            updates.extend(held.delivery.give());
        }
        let mut reports = Vec::new();
        if !updates.is_empty() {
            reports.push(PullRequestWatchReport { updates }.into());
        }
        let workflows = record
            .server_watches
            .workflows
            .iter_mut()
            .flat_map(|w| w.delivery.give())
            .collect::<Vec<_>>();
        if !workflows.is_empty() {
            reports.push(Report::WorkflowWatch(workflows));
        }
        reports
    }

    /// Takes up that a Provider has what was handed over of `session_id`'s
    /// Watches, owed no longer: but for what was found since, or of a Watch
    /// stopped meanwhile, which had nothing left to take.
    pub(super) fn watch_report_taken(&mut self, storage: &StorageSink, session_id: SessionId) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let mut taken = false;
        for held in &mut record.server_watches.pull_requests {
            taken |= held.delivery.taken();
        }
        record.server_watches.workflows.retain_mut(|w| {
            taken |= w.delivery.taken();
            !w.ended || !w.delivery.owed.is_empty()
        });
        if taken {
            self.sync_server_watches(storage, session_id);
        }
    }

    /// Takes up that no Provider took what was handed over: it waits as it
    /// did, with whatever was found since behind it.
    pub(super) fn watch_report_refused(&mut self, storage: &StorageSink, session_id: SessionId) {
        let Some(record) = self.sessions.get_mut(&session_id) else {
            return;
        };
        for held in &mut record.server_watches.pull_requests {
            held.delivery.handed = 0;
            held.condense();
        }
        for w in &mut record.server_watches.workflows {
            w.delivery.handed = 0;
        }
        self.sync_server_watches(storage, session_id);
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
                        by: ClosingBy::Command(*id),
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
                    record.pull_request_closings.retain(|closing| {
                        closing.finished || matches!(closing.by, ClosingBy::Tool(_))
                    });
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
                .position(|closing| closing.by == ClosingBy::Command(activity))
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
            self.tell_server_watcher(ServerWatchNotice::AgentClosed(session_id));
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
            self.tell_server_watcher(ServerWatchNotice::TurnSettled {
                session_id,
                checkout,
            });
        }
    }
}

/// The Watch Outcomes recording in `turn_id`, which carries `reports`, what
/// of them Watches of pull requests told.
pub(super) fn watch_outcomes(turn_id: TurnId, reports: &[Report]) -> Vec<SessionChange> {
    let mut changes = Vec::new();
    let mut add = |status, description, summary| {
        changes.push(SessionChange::ActivityAdded {
            activity: Activity::WatchOutcome {
                id: ActivityId::new(),
                turn_id,
                status,
                description,
                summary: Some(summary),
            },
        });
    };
    for report in reports {
        match report {
            Report::PullRequestWatch(report) => {
                for update in &report.updates {
                    add(
                        update.outcome(),
                        format!("Watching pull request #{}", update.pull_request.number),
                        update.summary(),
                    );
                }
            }
            Report::WorkflowWatch(updates) => {
                for update in updates {
                    add(
                        update.status,
                        format!("Watching {}", update.description),
                        update.news.clone(),
                    );
                }
            }
            _ => {}
        }
    }
    changes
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
            .watch_pull_request(session_id, link(7), None, false, None)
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
            .watch_pull_request(session_id, link(7), None, false, None)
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
                None,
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
            .watch_pull_request(session_id, link(7), None, false, None)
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
                .watch_pull_request(session_id, link(number), None, false, None)
                .unwrap();
        }
        let merged = PullRequestWatchUpdate::merged(pull_request(7), "main", None);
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
        drop(third.hydrate(session_id).await.unwrap());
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
        assert!(
            third.snapshot(session_id).unwrap().activities.is_empty(),
            "nothing was told until a Provider has it"
        );
        // Its Provider does not take it, so it is owed still, but for what is
        // of a pull request since unlinked.
        third.hold_reports_again(session_id, reports.clone());
        third.watch_wake_failed(session_id, "busy");
        assert_eq!(third.take_held_reports(session_id), reports);
        third.reports_delivered(session_id, turn_id, &reports);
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
        writer.shutdown().await.unwrap();
    }

    /// What a Provider was being handed as the Server died is told by the
    /// next: at least once, never not at all.
    #[tokio::test]
    async fn what_was_being_handed_over_as_the_server_stopped_is_owed_still() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, first) = store(data_dir.path()).await;
        let session_id = idle(&first, origin.path());
        first
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        let merged = PullRequestWatchUpdate::merged(pull_request(7), "main", None);
        first.record_watch_findings(session_id, vec![ended(&target(&first, 7), merged.clone())]);
        let directory = origin.path().to_owned();
        let directory = first
            .session(session_id)
            .map_or(directory, |session| session.execution_directory.path);
        assert!(matches!(
            first.begin_report_continuation(session_id, agent(), &directory),
            Ok(ReportContinuation::Began(..))
        ));
        writer.shutdown().await.unwrap();
        drop(first);

        let (writer, second) = store(data_dir.path()).await;
        assert_eq!(second.sessions_owing_watch_wakes(), [(session_id, 0)]);
        drop(second.hydrate(session_id).await.unwrap());
        let again = second.take_held_reports(session_id);
        let told = Report::from(PullRequestWatchReport {
            updates: vec![merged],
        });
        assert_eq!(again, [told]);
        let turn_id = second.snapshot(session_id).unwrap().turns[1].id;
        second.reports_delivered(session_id, turn_id, &again);
        writer.shutdown().await.unwrap();
        drop(second);

        let (writer, third) = store(data_dir.path()).await;
        assert!(third.sessions_owing_watch_wakes().is_empty());
        writer.shutdown().await.unwrap();
    }

    /// Whatever stops a Watch while a Provider is handed what it found takes
    /// that back, whether the Provider then takes it or not.
    #[tokio::test]
    async fn a_watch_stopped_while_its_news_is_handed_over_wakes_nobody() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        let told = |changes: &str| {
            let mut reading = crate::forge::pr_watch::WatchReading {
                changes: vec![crate::forge::pr_watch::WatchChange::Conflicting],
                next: PullRequestWatch::starting(
                    SessionTimestamp(1),
                    PullRequestWatchUntil::Checks,
                    None,
                    false,
                ),
                exhausted: false,
            };
            reading.next.head_sha = Some(changes.repeat(10));
            PullRequestWatchUpdate::changed(pull_request(7), "main", &reading)
        };
        type Stop = fn(&SessionStore, SessionId);
        let stops: [(&str, Stop); 4] = [
            ("interrupted", |store, session_id| {
                store.end_server_watches(session_id);
            }),
            ("settled", |store, session_id| {
                store.settle(session_id, true).unwrap();
                store.settle(session_id, false).unwrap();
            }),
            ("unwatched", |store, session_id| {
                store
                    .unwatch_pull_request(session_id, &pull_request(7))
                    .unwrap();
            }),
            ("watched again", |store, session_id| {
                store
                    .unwatch_pull_request(session_id, &pull_request(7))
                    .unwrap();
                store
                    .watch_pull_request(session_id, link(7), None, false, None)
                    .unwrap();
            }),
        ];
        for (how, stop) in stops {
            store
                .watch_pull_request(session_id, link(7), None, false, None)
                .unwrap();
            let finding = found(&target(&store, 7), false, Some(told("a")));
            assert!(store.record_watch_findings(session_id, vec![finding]));
            let handed = store.take_held_reports(session_id);
            assert_eq!(handed.len(), 1, "{how}");
            stop(&store, session_id);
            store.hold_reports_again(session_id, handed);
            store.watch_wake_failed(session_id, "refused");
            assert!(!store.owes_watch_wake(session_id), "{how}");
            assert!(store.take_held_reports(session_id).is_empty(), "{how}");
            store.end_server_watches(session_id);
        }
        // What the next Watch finds meanwhile is no part of what was taken.
        store
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        let finding = |found_in: &str| {
            let target = target(&store, 7);
            store.record_watch_findings(
                session_id,
                vec![found(&target, false, Some(told(found_in)))],
            );
        };
        finding("a");
        let handed = store.take_held_reports(session_id);
        finding("b");
        let turn_id = store.snapshot(session_id).unwrap().turns[0].id;
        store.reports_delivered(session_id, turn_id, &handed);
        assert_eq!(
            store.take_held_reports(session_id),
            [Report::from(PullRequestWatchReport {
                updates: vec![told("b")]
            })]
        );
        writer.shutdown().await.unwrap();
    }

    /// An Agent nobody can wake is owed no heap of updates, and loses none of
    /// what came of its pull request.
    #[tokio::test]
    async fn updates_past_what_is_told_apart_are_told_as_one() {
        use crate::forge::pr_watch::{
            CheckStatus, Remark, WatchChange, WatchReading, WatchedCheck,
        };
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        store
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        let update = |change: WatchChange| {
            let next = target(&store, 7).watch;
            PullRequestWatchUpdate::changed(
                pull_request(7),
                "main",
                &WatchReading {
                    changes: vec![change],
                    next,
                    exhausted: false,
                },
            )
        };
        let remark = |number: u64| {
            WatchChange::Remarks(vec![Remark {
                id: number.to_string(),
                author: Some("octo".into()),
                body: format!("Remark {number}."),
                created_at: SessionTimestamp(number),
                edited_at: None,
                url: None,
                path: None,
                review_state: None,
            }])
        };
        let failed = |number: u64| {
            WatchChange::ChecksFailed(vec![WatchedCheck {
                name: format!("job {number}"),
                status: CheckStatus::Failure,
                url: None,
                required: false,
                run: None,
            }])
        };
        let owed = || {
            let state = store.state.lock().unwrap();
            state.sessions[&session_id].server_watches.pull_requests[0]
                .delivery
                .owed
                .clone()
        };
        let finds = |change| {
            let target = target(&store, 7);
            store.record_watch_findings(
                session_id,
                vec![found(&target, true, Some(update(change)))],
            );
        };
        finds(WatchChange::Conflicting);
        for number in 1..=8 {
            finds(remark(number));
        }
        assert_eq!(owed().len(), 2, "comments are told together");
        for number in 1..=8 {
            finds(failed(number));
            finds(remark(10 + number));
        }
        assert!(owed().len() <= OWED_UPDATES, "{}", owed().len());
        let reports = store.take_held_reports(session_id);
        let told = reports[0].to_string();
        assert!(told.contains("conflicts with its base branch"), "{told}");
        for number in 1..=8 {
            assert!(
                told.contains(&format!("- job {number}\n")),
                "{number}: {told}"
            );
        }
        assert!(told.contains("- 16 new comments:"), "{told}");
        writer.shutdown().await.unwrap();
    }

    /// A Watch that cannot be recorded leaves nothing watched, linked or
    /// stopped that was not.
    #[tokio::test]
    async fn a_watch_that_cannot_be_recorded_changes_nothing() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        store
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        let before = (
            target(&store, 7).watch,
            store.session_summary(session_id).unwrap(),
        );
        writer.shutdown().await.unwrap();
        let until = Some(PullRequestWatchUntil::Merged);
        for number in [7, 8] {
            assert_eq!(
                store.watch_pull_request(session_id, link(number), until, false, None),
                Err(WatchRefused::Link(PullRequestLinkError::Storage))
            );
        }
        assert_eq!(
            store.unwatch_pull_request(session_id, &pull_request(7)),
            Err(PullRequestLinkError::Storage)
        );
        let after = store.session_summary(session_id).unwrap();
        assert_eq!(store.watched_pull_requests().len(), 1);
        assert_eq!((target(&store, 7).watch, after), before);
    }

    /// What an Agent did itself it needs no telling of; what it left the host
    /// to do, by `--auto`, is none of its acts by then.
    #[test]
    fn an_agent_is_told_only_of_ends_that_are_none_of_its_own_acts() {
        let by_command = |command: &str| Closing {
            by: ClosingBy::Command(ActivityId::new()),
            closes: closed_by(command).unwrap(),
            finished: true,
        };
        let by_tool = |number| Closing {
            by: ClosingBy::Tool(number),
            closes: ClosedPullRequests::This(pull_request(number)),
            finished: false,
        };
        let merged = PullRequestWatchUpdate::merged(pull_request(7), "main", None);
        let closed = PullRequestWatchUpdate::closed(pull_request(7));
        let unreadable = PullRequestWatchUpdate::unreadable(
            pull_request(7),
            8,
            crate::protocol::ForgeErrorKind::NotFound,
        );
        for (closings, silent) in [
            (vec![by_command("gh pr merge 7 --squash")], true),
            (vec![by_command("gh pr close")], true),
            (vec![by_command("gh pr merge 8")], false),
            (vec![by_tool(8), by_tool(7)], true),
            (vec![by_tool(8)], false),
            // Asked of with `--auto`, its act was over once the host took it,
            // and was read past with the pull request open.
            (Vec::new(), false),
        ] {
            assert_eq!(tells_of_its_own_act(&closings, &merged), silent);
            assert_eq!(tells_of_its_own_act(&closings, &closed), silent);
            assert!(!tells_of_its_own_act(&closings, &unreadable));
        }
    }

    #[tokio::test]
    async fn a_pull_request_a_tool_closes_ends_its_watch_in_silence_once_done() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        let watch = || {
            store
                .watch_pull_request(session_id, link(7), None, false, None)
                .unwrap();
            target(&store, 7)
        };
        let merged = || PullRequestWatchUpdate::merged(pull_request(7), "main", None);
        // Seen merged before the host's answer reached the Tool.
        let watched_now = watch();
        let closing = store.agent_closes_pull_request(session_id, &pull_request(7));
        assert!(!store.record_watch_findings(session_id, vec![ended(&watched_now, merged())]));
        closing.done();
        assert_eq!(watched(&store, session_id), [None]);
        // Or after it.
        watch();
        store
            .agent_closes_pull_request(session_id, &pull_request(7))
            .done();
        assert_eq!(watched(&store, session_id), [None]);
        assert_eq!(monitoring(&store, session_id), None);
        // The host would not, so whoever merges it later is news.
        let watched_now = watch();
        drop(store.agent_closes_pull_request(session_id, &pull_request(7)));
        assert!(store.record_watch_findings(session_id, vec![ended(&watched_now, merged())]));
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
            .watch_pull_request(session_id, link(7), None, true, None)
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
        drop(second.hydrate(session_id).await.unwrap());
        assert_eq!(target(&second, 7).watch.checks_pending, Some(false));
        assert!(!watched(&second, session_id)[0].unwrap().holding);
        second.end_server_watches(session_id);
        second
            .watch_pull_request(session_id, link(7), None, false, None)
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
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        assert!(target(&third, 7).watch.failed_checks.is_empty());
        drop(third.hydrate(session_id).await.unwrap());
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
        let mut notices = store.hear_server_watches();
        let mut read = || match notices.try_recv() {
            Ok(ServerWatchNotice::Read(pull_request)) => Some(pull_request.number),
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        };
        store
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        assert_eq!(read(), Some(7), "its baseline is read now");
        // Watched again, it only goes on.
        store
            .watch_pull_request(session_id, link(7), None, false, None)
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

    /// Checks asked to run again are waited for from there, and the pull
    /// request is read at once, for whoever watches it.
    #[tokio::test]
    async fn checks_run_again_are_waited_for_again() {
        let data_dir = tempfile::tempdir().unwrap();
        let origin = tempfile::tempdir().unwrap();
        let (writer, store) = store(data_dir.path()).await;
        let session_id = idle(&store, origin.path());
        store
            .watch_pull_request(session_id, link(7), None, false, None)
            .unwrap();
        store.record_watch_findings(session_id, vec![found(&target(&store, 7), false, None)]);
        assert_eq!(monitoring(&store, session_id), None);
        let mut notices = store.hear_server_watches();
        store.checks_run_again(&pull_request(8));
        assert!(notices.try_recv().is_err(), "another's are no news of it");
        store.checks_run_again(&pull_request(7));
        assert!(matches!(
            notices.try_recv(),
            Ok(ServerWatchNotice::Read(read)) if read.number == 7
        ));
        let watch = watched(&store, session_id)[0].unwrap();
        assert_eq!((watch.checks_pending, watch.holding), (None, true));
        assert!(monitoring(&store, session_id).is_some());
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
            .watch_pull_request(session_id, link(7), None, false, None)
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
