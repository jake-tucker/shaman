//! One scheduler for all server-run watches (ADRs 0111 and 0125). A sweep
//! shares reads across sessions and wakes agents with pending reports. The
//! workflow-specific reads live in [`super::workflow_watches`].
//!
//! Every sweep asks each Forge Host for every watched pull request's
//! fingerprint in one batch, and reads a pull request whole only where that
//! moved, or it was last read long enough ago that what no fingerprint shows
//! may have. What cannot wait for a sweep is read at once: a pull request
//! just watched, pushed, or merged by the Agent itself. One pass runs at a
//! time, so no answer lands over one to a later question.
//!
//! All of it spends the background share of a host's rate limit, and nothing
//! while the host asks to be left alone. A host that does not answer is asked
//! again at the next sweep for as long as it takes; one that answers that the
//! pull request is not to be read, [`READ_FAILURES`] times in a row, ends its
//! Watches, and the Agents are told why.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use tokio::sync::{Semaphore, mpsc, watch};

use crate::{
    clock::ServerClock,
    forge::{
        FRESHNESS_CEILING, Forge, ForgeError, ForgeHost, Priority, PullRequestWatchTimings,
        pr_watch::{self, NO_CHECKS_AFTER, reads::Fingerprint},
    },
    protocol::{
        CheckoutAssociation, ForgeErrorKind, PullRequestRef, PullRequestState, SessionId,
        SessionTimestamp, SettingsSnapshot,
    },
    provider::{ProviderOrchestrator, PullRequestWatchUpdate},
    sessions::{ServerWatchNotice, SessionStore, WatchFinding, WatchOutcome, WatchedTarget},
    source_control::SourceControlService,
};

/// How many pull requests are read whole at once.
const READS_AT_ONCE: usize = 4;
/// How many times in a row a Forge Host may refuse to show a pull request
/// before its Watches end.
pub(super) const READ_FAILURES: u32 = 8;

/// What the poller works with.
pub(super) struct ServerWatcher {
    pub(super) forge: Forge,
    pub(super) sessions: SessionStore,
    pub(super) providers: ProviderOrchestrator,
    pub(super) source_control: SourceControlService,
    pub(super) settings: watch::Receiver<SettingsSnapshot>,
    pub(super) clock: ServerClock,
    pub(super) timings: PullRequestWatchTimings,
}

/// One pull request and every Watch of it.
struct Group {
    pull_request: PullRequestRef,
    targets: Vec<WatchedTarget>,
}

impl Group {
    fn watches(&self) -> HashSet<WatchId> {
        self.targets
            .iter()
            .map(|target| WatchId {
                session_id: target.session_id,
                started_at: target.watch.started_at,
            })
            .collect()
    }
}

/// What tells one Watch of a pull request from any other of it: whose it is,
/// and when it started, as no two of one Session's start at one moment.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct WatchId {
    session_id: SessionId,
    started_at: SessionTimestamp,
}

/// How a pull request stood when it was last read.
#[derive(Clone)]
struct LastRead {
    /// When it was read, and when everything said on it was.
    at: SessionTimestamp,
    remarks_at: SessionTimestamp,
    fingerprint: Option<Fingerprint>,
    /// Whether it was found with anything still moving.
    in_flight: bool,
    /// Whether what was said on it could be read.
    remarks_read: bool,
    /// The Watches that were told of it.
    watches: HashSet<WatchId>,
}

/// When each Session whose Agent is owed something is next to be woken to be
/// told it, where that is not at once.
type Waking = HashMap<SessionId, SessionTimestamp>;

/// What is remembered of each watched pull request between looks, in memory
/// alone: a restarted Server reads each whole again.
#[derive(Default)]
struct Known {
    read: HashMap<PullRequestRef, LastRead>,
    /// How many times in a row each was refused.
    refused: HashMap<PullRequestRef, u32>,
}

/// What of a pull request is to be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Plan {
    Nothing,
    /// Where it stands, and its checks.
    Standing,
    /// Everything said on it besides.
    Whole,
}

/// What one look at a pull request came to.
struct Look {
    pull_request: PullRequestRef,
    /// What each Watch of it is to take in.
    findings: Vec<(SessionId, WatchFinding)>,
    /// What to remember of it: what was read, or to read it whole next time.
    read: Option<LastRead>,
    refused: Option<u32>,
}

impl ServerWatcher {
    /// Polls from now until `shutdown`.
    pub(super) fn spawn(self, shutdown: watch::Receiver<bool>) {
        let notices = self.sessions.hear_server_watches();
        let watcher = Arc::new(self);
        tokio::spawn(Box::pin(watcher.run(notices, shutdown)));
    }

    async fn run(
        self: Arc<Self>,
        mut notices: mpsc::UnboundedReceiver<ServerWatchNotice>,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let mut known = Known::default();
        let mut waking = Waking::new();
        let mut next_sweep = self.clock.now();
        loop {
            let deadline = self.sessions.workflow_deadline();
            let wake_at = waking
                .values()
                .copied()
                .chain(deadline)
                .fold(next_sweep, Ord::min);
            let heard = tokio::select! {
                biased;
                _ = crate::provider::wait_for_shutdown(&mut shutdown) => return,
                Some(notice) = notices.recv() => Some(notice),
                () = self.clock.sleep_until(wake_at) => None,
            };
            // A stopping Server lets go of whatever it was reading: nothing
            // found lands until all of it has.
            let acted = async {
                match heard {
                    Some(first) => {
                        let mut heard = vec![first];
                        while let Ok(notice) = notices.try_recv() {
                            heard.push(notice);
                        }
                        self.act_on(heard, &mut known, &mut waking).await;
                    }
                    None => {
                        let now = self.clock.now();
                        if now >= next_sweep {
                            next_sweep = later(now, self.timings.sweep);
                            self.sweep(&mut known, &mut waking).await;
                        } else if deadline.is_some_and(|at| now >= at) {
                            self.sessions.end_unreadable_server_watches();
                            super::workflow_watches::poll(&self.forge, &self.sessions, now, true)
                                .await;
                        }
                        self.wake_owed(&mut waking);
                    }
                }
            };
            tokio::select! {
                biased;
                _ = crate::provider::wait_for_shutdown(&mut shutdown) => return,
                () = acted => {}
            }
        }
    }

    /// Looks at once at every pull request `heard` tells of.
    async fn act_on(
        self: &Arc<Self>,
        heard: Vec<ServerWatchNotice>,
        known: &mut Known,
        waking: &mut Waking,
    ) {
        let mut now = BTreeSet::new();
        let mut closed = Vec::new();
        for notice in heard {
            match notice {
                ServerWatchNotice::WorkflowStarted => self.wake_owed(waking),
                ServerWatchNotice::Read(pull_request) => {
                    now.extend(pull_request.normalized());
                }
                ServerWatchNotice::AgentClosed(session_id) => {
                    // What it finished by now is what this pass reads past.
                    closed.push((
                        session_id,
                        self.sessions.finished_agent_closings(session_id),
                    ));
                    now.extend(
                        self.sessions
                            .watched_pull_requests()
                            .into_iter()
                            .filter(|target| target.session_id == session_id)
                            .map(|target| target.pull_request),
                    );
                }
                ServerWatchNotice::TurnSettled {
                    session_id,
                    checkout,
                } => {
                    // Git may take its time, and holds nothing else up.
                    let watcher = self.clone();
                    tokio::spawn(async move { watcher.turn_settled(session_id, &checkout).await });
                }
                ServerWatchNotice::WakeFailed(session_id) => {
                    let failed = self
                        .sessions
                        .sessions_owing_watch_wakes()
                        .into_iter()
                        .find(|(owing, _)| *owing == session_id)
                        .map(|(_, failed)| failed);
                    if let Some(failed) = failed {
                        let backoff = self
                            .timings
                            .wake_backoff
                            .saturating_mul(1 << failed.saturating_sub(1).min(8));
                        waking.insert(session_id, later(self.clock.now(), backoff));
                    }
                }
            }
        }
        if !now.is_empty() {
            self.pass(Some(&now), known, waking).await;
        }
        for (session_id, seen) in closed {
            self.sessions.forget_agent_closings(session_id, &seen);
        }
    }

    /// Takes up that a Turn of `session_id` in `checkout` settled: where the
    /// branch it works on stands elsewhere than its pull request did when
    /// last read, the Turn may have pushed it.
    async fn turn_settled(&self, session_id: SessionId, checkout: &CheckoutAssociation) {
        let Ok(standing) = self.source_control.branch_standing(&checkout.root).await else {
            return;
        };
        let (Some(branch), Some(head)) = (standing.branch, standing.head_sha) else {
            return;
        };
        // A branch may be pushed under another name than it has here.
        let pushed_as = standing
            .upstream_ref
            .as_deref()
            .and_then(|upstream| upstream.split_once('/'))
            .map(|(_, name)| name.to_owned());
        let moved = self
            .sessions
            .watched_pull_requests()
            .into_iter()
            .filter(|target| target.session_id == session_id)
            .filter(|target| {
                target
                    .watch
                    .head_sha
                    .as_ref()
                    .is_some_and(|read| *read != head)
            })
            .filter_map(|target| target.head_branch)
            .filter(|name| *name == branch || Some(name) == pushed_as.as_ref())
            .collect::<BTreeSet<_>>();
        for name in moved {
            self.sessions.branch_pushed(&checkout.repository, &name);
        }
    }

    /// Looks at every watched pull request, letting go first of those whose
    /// Sessions have been left alone.
    async fn sweep(&self, known: &mut Known, waking: &mut Waking) {
        let auto_settle = self.settings.borrow().settings.sidebar.auto_settle;
        self.sessions
            .end_abandoned_pull_request_watches(auto_settle, self.clock.now());
        self.sessions.end_unreadable_server_watches();
        tokio::join!(
            self.pass(None, known, waking),
            super::workflow_watches::poll(&self.forge, &self.sessions, self.clock.now(), false)
        );
    }

    /// Wakes every Agent owed what a Watch found whose moment has come: one
    /// whose last wake failed long enough ago, one that was in no state to be
    /// told, and, as the Server starts, one it stopped before waking.
    fn wake_owed(&self, waking: &mut Waking) {
        let now = self.clock.now();
        waking.retain(|_, at| *at > now);
        let owing = self.sessions.sessions_owing_watch_wakes();
        waking.retain(|session_id, _| owing.iter().any(|(owing, _)| owing == session_id));
        for (session_id, _) in owing {
            if !waking.contains_key(&session_id) {
                self.wake(session_id, waking);
            }
        }
    }

    /// Wakes `session_id`'s Agent, not to be woken again for what it is owed
    /// now until that has had time to come to something, or failed.
    fn wake(&self, session_id: SessionId, waking: &mut Waking) {
        waking.insert(session_id, later(self.clock.now(), self.timings.sweep));
        let providers = self.providers.clone();
        tokio::spawn(async move { providers.wake_for_server_watches(session_id).await });
    }

    /// Looks at every watched pull request, or at once and whole at those of
    /// `only`, and has each Session take in all that was found for it
    /// together.
    async fn pass(
        &self,
        only: Option<&BTreeSet<PullRequestRef>>,
        known: &mut Known,
        waking: &mut Waking,
    ) {
        let mut groups = BTreeMap::<PullRequestRef, Vec<WatchedTarget>>::new();
        for target in self.sessions.watched_pull_requests() {
            if only.is_none_or(|only| only.contains(&target.pull_request)) {
                groups
                    .entry(target.pull_request.clone())
                    .or_default()
                    .push(target);
            }
        }
        if only.is_none() {
            known.read.retain(|read, _| groups.contains_key(read));
            known.refused.retain(|read, _| groups.contains_key(read));
        }
        // Every fingerprint is asked for at once, so the host is asked in one
        // batch, and each pull request is read as its own comes back.
        let reads = Semaphore::new(READS_AT_ONCE);
        let looks =
            futures_util::future::join_all(groups.into_iter().map(|(pull_request, targets)| {
                let last = known.read.get(&pull_request).cloned();
                let refused = known
                    .refused
                    .get(&pull_request)
                    .copied()
                    .unwrap_or_default();
                let group = Group {
                    pull_request,
                    targets,
                };
                self.look(group, last, refused, only.is_some(), &reads)
            }))
            .await;
        let mut found = HashMap::<SessionId, Vec<WatchFinding>>::new();
        for look in looks {
            match look.read {
                Some(read) => known.read.insert(look.pull_request.clone(), read),
                None => known.read.remove(&look.pull_request),
            };
            match look.refused {
                Some(refused) => known.refused.insert(look.pull_request, refused),
                None => known.refused.remove(&look.pull_request),
            };
            for (session_id, finding) in look.findings {
                found.entry(session_id).or_default().push(finding);
            }
        }
        for (session_id, findings) in found {
            if self.sessions.record_watch_findings(session_id, findings) {
                self.wake(session_id, waking);
            }
        }
    }

    async fn look(
        &self,
        group: Group,
        last: Option<LastRead>,
        refused: u32,
        at_once: bool,
        reads: &Semaphore,
    ) -> Look {
        let fingerprint = match self.forge.watch_fingerprint(&group.pull_request).await {
            Ok(fingerprint) => Some(fingerprint),
            Err(error) if is_paused(&error) => {
                return Look {
                    findings: self.already_merged(&group),
                    pull_request: group.pull_request,
                    read: last,
                    refused: Some(refused),
                };
            }
            Err(error) => {
                tracing::debug!(
                    pull_request = %group.pull_request.page(),
                    "a watched pull request's fingerprint could not be read: {error}"
                );
                None
            }
        };
        let now = self.clock.now();
        let plan = if at_once {
            Plan::Whole
        } else {
            plan(
                &group,
                last.as_ref(),
                fingerprint.as_ref(),
                now,
                &self.timings,
            )
        };
        if plan == Plan::Nothing {
            // Only where the host said so was it looked at: left unread for
            // want of a fingerprint, nothing is known of it but what was.
            let unmoved =
                |target: &WatchedTarget| finding(target, now, WatchOutcome::Unmoved, None);
            return Look {
                refused: fingerprint.is_none().then_some(refused),
                findings: fingerprint
                    .iter()
                    .flat_map(|_| group.targets.iter().map(unmoved))
                    .collect(),
                pull_request: group.pull_request,
                read: last,
            };
        }
        let _read = reads.acquire().await;
        self.read(group, last, fingerprint, refused, plan).await
    }

    /// Reads a pull request as `plan` says and takes in what is news of it.
    async fn read(
        &self,
        mut group: Group,
        last: Option<LastRead>,
        fingerprint: Option<Fingerprint>,
        refused: u32,
        plan: Plan,
    ) -> Look {
        // The fingerprint's answer, if none before it, says how the host's
        // clock stands.
        if let Some(host) = ForgeHost::parse(&group.pull_request.host) {
            for target in &mut group.targets {
                let started = target.watch.started_at;
                target
                    .watch
                    .start_on_the_hosts_clock(self.forge.on_the_hosts_clock(&host, started));
            }
        }
        let pull_request = &group.pull_request;
        let since = group
            .targets
            .iter()
            .map(|target| target.watch.remarks_through)
            .min()
            .unwrap_or(SessionTimestamp(0));
        let remarks = async {
            match plan {
                Plan::Whole => Some(self.forge.remarks(pull_request, since).await),
                _ => None,
            }
        };
        let (read, remarks) = tokio::join!(
            self.forge
                .watched_pull_request(pull_request, Priority::Background),
            remarks
        );
        let now = self.clock.now();
        let read = match read {
            Ok(read) => read,
            Err(error) => return self.unread(group, refused, &error, now),
        };
        self.sessions.record_pull_request_snapshot(
            pull_request,
            Some(&read.detail.url),
            &read.detail.snapshot,
        );
        let ended = match read.detail.snapshot.state {
            PullRequestState::Merged => Some(PullRequestWatchUpdate::merged(
                pull_request.clone(),
                &read.detail.snapshot.base_branch,
                read.merge_commit.as_deref(),
            )),
            PullRequestState::Closed => Some(PullRequestWatchUpdate::closed(pull_request.clone())),
            PullRequestState::Open | PullRequestState::Unknown => None,
        };
        if let Some(update) = ended {
            let ended = |target: &WatchedTarget| {
                finding(target, now, WatchOutcome::Ends(None), Some(update.clone()))
            };
            return Look {
                findings: group.targets.iter().map(ended).collect(),
                pull_request: group.pull_request,
                read: None,
                refused: None,
            };
        }
        // Checks and conflicts are told of though what was said could not be
        // read; that waits for the next pass.
        let (remarks, remarks_read) = match remarks {
            Some(Ok(remarks)) => (remarks, true),
            Some(Err(error)) => {
                if !is_paused(&error) {
                    tracing::info!(
                        pull_request = %pull_request.page(),
                        "what was said on a watched pull request could not be read: {error}"
                    );
                }
                (None, false)
            }
            None => (None, last.as_ref().is_some_and(|last| last.remarks_read)),
        };
        let findings = group
            .targets
            .iter()
            .map(|target| {
                let reading =
                    pr_watch::evaluate(&target.watch, &read.watched, remarks.as_deref(), now);
                let update = (!reading.changes.is_empty()).then(|| {
                    PullRequestWatchUpdate::changed(
                        pull_request.clone(),
                        &read.detail.snapshot.base_branch,
                        &reading,
                    )
                });
                let next = Box::new(reading.next);
                let outcome = if reading.exhausted {
                    WatchOutcome::Ends(Some(next))
                } else {
                    WatchOutcome::GoesOn(next)
                };
                finding(target, now, outcome, update)
            })
            .collect();
        let remarks_at = match (plan, last) {
            (Plan::Whole, _) | (_, None) => now,
            (_, Some(last)) => last.remarks_at,
        };
        Look {
            findings,
            read: Some(LastRead {
                at: now,
                remarks_at,
                fingerprint,
                in_flight: read.in_flight(),
                remarks_read,
                watches: group.watches(),
            }),
            refused: None,
            pull_request: group.pull_request,
        }
    }

    /// What comes of a pull request that could not be read, for `error`.
    fn unread(
        &self,
        group: Group,
        refused: u32,
        error: &ForgeError,
        now: SessionTimestamp,
    ) -> Look {
        let mut findings = self.already_merged(&group);
        let mut refused = Some(refused);
        match error.kind {
            ForgeErrorKind::RateLimited { .. } => {}
            // A host may be silent for longer than any number of sweeps, and
            // the pull request is none the worse for it.
            ForgeErrorKind::UpstreamUnavailable | ForgeErrorKind::Unknown => {
                tracing::debug!(
                    pull_request = %group.pull_request.page(),
                    "a watched pull request could not be read: {error}"
                );
                refused = None;
            }
            ForgeErrorKind::NotConfigured
            | ForgeErrorKind::HostDisabled
            | ForgeErrorKind::Unauthenticated
            | ForgeErrorKind::Forbidden
            | ForgeErrorKind::NotFound
            | ForgeErrorKind::UnsupportedHostFeature => {
                let times = refused.unwrap_or_default() + 1;
                tracing::info!(
                    pull_request = %group.pull_request.page(),
                    times,
                    "a watched pull request was refused: {error}"
                );
                refused = Some(times);
                if times >= READ_FAILURES {
                    refused = None;
                    for target in group.targets.iter().filter(|target| !target.merged) {
                        let update = PullRequestWatchUpdate::unreadable(
                            group.pull_request.clone(),
                            times,
                            error.kind,
                        );
                        findings.push(finding(target, now, WatchOutcome::Ends(None), Some(update)));
                    }
                }
            }
        }
        Look {
            findings,
            pull_request: group.pull_request,
            read: None,
            refused,
        }
    }

    /// What ends the Watches of `group` whose Sessions have seen their pull
    /// request merged already, which no silence of its host holds back.
    fn already_merged(&self, group: &Group) -> Vec<(SessionId, WatchFinding)> {
        let now = self.clock.now();
        group
            .targets
            .iter()
            .filter(|target| target.merged)
            .map(|target| {
                let update = PullRequestWatchUpdate::merged(
                    group.pull_request.clone(),
                    target.base_branch.as_deref().unwrap_or_default(),
                    None,
                );
                finding(target, now, WatchOutcome::Ends(None), Some(update))
            })
            .collect()
    }
}

fn finding(
    target: &WatchedTarget,
    checked_at: SessionTimestamp,
    outcome: WatchOutcome,
    update: Option<PullRequestWatchUpdate>,
) -> (SessionId, WatchFinding) {
    (
        target.session_id,
        WatchFinding {
            pull_request: target.pull_request.clone(),
            watch: target.watch.clone(),
            checked_at,
            outcome,
            update,
        },
    )
}

/// What of `group`'s pull request is to be read at `now`, `fingerprint` being
/// what it shows of itself, where that could be read.
fn plan(
    group: &Group,
    last: Option<&LastRead>,
    fingerprint: Option<&Fingerprint>,
    now: SessionTimestamp,
    timings: &PullRequestWatchTimings,
) -> Plan {
    let Some(last) = last.filter(|last| group.watches().is_subset(&last.watches)) else {
        return Plan::Whole;
    };
    let passed = |since: SessionTimestamp, wait| now >= later(since, wait);
    // Nothing moves on the host as the wait for a first check runs out, nor
    // where a push took back what was known of the checks.
    let checks_due = group.targets.iter().any(|target| {
        target.watch.checks_pending.is_none()
            || target
                .watch
                .checks_awaited_since
                .is_some_and(|since| passed(since, NO_CHECKS_AFTER))
    });
    let (whole, standing) = match (fingerprint, &last.fingerprint) {
        (Some(now_shows), Some(showed)) => (
            !last.remarks_read
                || now_shows.remarks != showed.remarks
                || passed(last.remarks_at, timings.reread),
            now_shows.status != showed.status
                // Checks may change places with their counts the same, and a
                // workflow waits for approval in none: what still moves is
                // believed no longer than this.
                || (last.in_flight && passed(last.at, FRESHNESS_CEILING)),
        ),
        (Some(_), None) => (true, true),
        (None, _) => (
            !last.remarks_read
                || last.in_flight
                || passed(last.remarks_at, timings.unfingerprinted_reread),
            false,
        ),
    };
    if whole {
        Plan::Whole
    } else if standing || checks_due {
        Plan::Standing
    } else {
        Plan::Nothing
    }
}

fn is_paused(error: &ForgeError) -> bool {
    matches!(error.kind, ForgeErrorKind::RateLimited { .. })
}

fn later(at: SessionTimestamp, by: Duration) -> SessionTimestamp {
    SessionTimestamp(at.0.saturating_add(u64::try_from(by.as_millis()).unwrap_or(u64::MAX)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        forge::pr_watch::PullRequestWatch,
        protocol::{ForgeKind, PullRequestWatchUntil},
    };

    const MINUTE: Duration = Duration::from_secs(60);

    fn group(session_id: SessionId) -> Group {
        let pull_request = PullRequestRef {
            forge: ForgeKind::GitHub,
            host: "github.com".into(),
            repository: "acme/widget".into(),
            number: 7,
        };
        let mut watch = PullRequestWatch::starting(
            SessionTimestamp(1),
            PullRequestWatchUntil::Checks,
            None,
            false,
        );
        watch.checks_pending = Some(false);
        Group {
            pull_request: pull_request.clone(),
            targets: vec![WatchedTarget {
                session_id,
                pull_request,
                watch,
                head_branch: None,
                base_branch: None,
                merged: false,
            }],
        }
    }

    fn shows(status: &str, remarks: &str) -> Fingerprint {
        Fingerprint {
            status: status.into(),
            remarks: remarks.into(),
        }
    }

    #[test]
    fn a_pull_request_is_read_again_only_where_it_moved_or_might_have() {
        let session_id = SessionId::new();
        let mut group = group(session_id);
        let at = SessionTimestamp(1_000_000);
        let after = |minutes: u32| later(at, MINUTE * minutes);
        let last = LastRead {
            at,
            remarks_at: at,
            fingerprint: Some(shows("green", "2")),
            in_flight: false,
            remarks_read: true,
            watches: group.watches(),
        };
        let timings = PullRequestWatchTimings::default();
        let plan =
            |group: &Group, last: Option<&LastRead>, shows: Option<&Fingerprint>, minutes| {
                super::plan(group, last, shows, after(minutes), &timings)
            };
        let same = shows("green", "2");
        assert_eq!(plan(&group, None, Some(&same), 2), Plan::Whole);
        assert_eq!(plan(&group, Some(&last), Some(&same), 2), Plan::Nothing);
        let red = shows("red", "2");
        assert_eq!(plan(&group, Some(&last), Some(&red), 2), Plan::Standing);
        let said = shows("green", "3");
        assert_eq!(plan(&group, Some(&last), Some(&said), 2), Plan::Whole);
        // An edit within a review's thread shows in no fingerprint.
        assert_eq!(plan(&group, Some(&last), Some(&same), 29), Plan::Nothing);
        assert_eq!(plan(&group, Some(&last), Some(&same), 30), Plan::Whole);
        // With none to go by, less long is trusted.
        assert_eq!(plan(&group, Some(&last), None, 8), Plan::Nothing);
        assert_eq!(plan(&group, Some(&last), None, 10), Plan::Whole);
        // What still moves is believed no longer than the checks' ceiling.
        let moving = LastRead {
            in_flight: true,
            ..last.clone()
        };
        assert_eq!(plan(&group, Some(&moving), Some(&same), 4), Plan::Nothing);
        assert_eq!(plan(&group, Some(&moving), Some(&same), 5), Plan::Standing);
        assert_eq!(plan(&group, Some(&moving), None, 2), Plan::Whole);
        let unheard = LastRead {
            remarks_read: false,
            ..last.clone()
        };
        assert_eq!(plan(&group, Some(&unheard), Some(&same), 2), Plan::Whole);
        // A push took back what was known of the checks.
        group.targets[0].watch.checks_pending = None;
        assert_eq!(plan(&group, Some(&last), Some(&same), 2), Plan::Standing);
        group.targets[0].watch.checks_pending = Some(true);
        group.targets[0].watch.checks_awaited_since = Some(at);
        assert_eq!(plan(&group, Some(&last), Some(&same), 14), Plan::Nothing);
        assert_eq!(plan(&group, Some(&last), Some(&same), 15), Plan::Standing);
        // Nor is one that started since told what came before it.
        group.targets[0].watch.started_at = SessionTimestamp(2);
        assert_eq!(plan(&group, Some(&last), Some(&same), 2), Plan::Whole);
    }
}
