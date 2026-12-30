//! The active server-run watches a session can inspect or stop (ADR-0125).
use super::{
    PullRequestLinkError, ServerWatchNotice, SessionStore, WatchRefused, posture::Asker,
    pull_request_watches::WAKE_ATTEMPTS,
};
use crate::{
    forge::workflows::{Details, Run, Target},
    protocol::{
        PullRequestWatchUntil, ServerWatchSummary, SessionId, SessionPullRequestLink,
        SessionTimestamp, WatchKind, WatchOutcomeStatus, WatchSummary,
    },
    provider::WorkflowUpdate,
    storage::{Delivery, StoredServerWatches},
};

impl<T> Delivery<T> {
    pub(super) fn wakes(&self) -> bool {
        !self.owed.is_empty() && self.failed_wakes < WAKE_ATTEMPTS
    }

    pub(super) fn refused(&mut self) {
        self.handed = 0;
    }

    fn pending(&self) -> Option<u32> {
        (!self.owed.is_empty()).then_some(self.failed_wakes)
    }

    fn wake_failed(&mut self) -> Option<u32> {
        if !self.wakes() {
            return None;
        }
        self.failed_wakes += 1;
        Some(self.failed_wakes)
    }

    pub(super) fn give(&mut self) -> std::iter::Cloned<std::slice::Iter<'_, T>>
    where
        T: Clone,
    {
        self.handed = self.owed.len();
        self.owed.iter().cloned()
    }

    pub(super) fn taken(&mut self) -> bool {
        let handed = std::mem::take(&mut self.handed);
        self.owed.drain(..handed);
        handed > 0
    }

    pub(super) fn push(&mut self, update: T) {
        self.owed.push(update);
        self.failed_wakes = 0;
    }
}

impl StoredServerWatches {
    /// Wake retries apply to pending news of either kind. Even after retries
    /// are exhausted, a provider can take the news at the next turn.
    pub(super) fn pending(&self) -> impl Iterator<Item = u32> {
        self.pull_requests
            .iter()
            .filter_map(|w| w.delivery.pending())
            .chain(self.workflows.iter().filter_map(|w| w.delivery.pending()))
    }

    pub(super) fn wake_backoff(&self) -> Option<u32> {
        self.pending().filter(|count| *count < WAKE_ATTEMPTS).max()
    }

    pub(super) fn wake_failed(&mut self) -> Option<u32> {
        self.pull_requests
            .iter_mut()
            .filter_map(|w| w.delivery.wake_failed())
            .chain(
                self.workflows
                    .iter_mut()
                    .filter_map(|w| w.delivery.wake_failed()),
            )
            .max()
    }
}

fn pull_request_summary(link: &SessionPullRequestLink) -> Option<ServerWatchSummary> {
    let watch = link.watch?;
    let pr = &link.pull_request;
    Some(ServerWatchSummary {
        id: format!(
            "pr-{}-{}-{}-{}",
            pr.host, pr.repository, pr.number, watch.started_at.0
        ),
        kind: WatchKind::PullRequest,
        description: format!("{} #{}", pr.repository, pr.number),
        status: if !watch.holding {
            "Watching for updates"
        } else if watch.until == PullRequestWatchUntil::Merged {
            "Waiting for merge"
        } else {
            "Waiting for checks"
        }
        .into(),
        url: Some(pr.page()),
        started_at: watch.started_at,
    })
}

impl SessionStore {
    pub(crate) fn server_watches(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<ServerWatchSummary>, PullRequestLinkError> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let links = state.linked_pull_requests(session_id)?;
        let mut watches = links
            .iter()
            .filter_map(pull_request_summary)
            .collect::<Vec<_>>();
        if let Some(record) = state.sessions.get(&session_id) {
            watches.extend(
                record
                    .server_watches
                    .workflows
                    .iter()
                    .filter(|watch| !watch.ended)
                    .map(|watch| watch.summary.clone()),
            );
        }
        watches.sort_by_key(|watch| watch.started_at);
        Ok(watches)
    }

    pub(crate) fn stop_server_watch(
        &self,
        session_id: SessionId,
        id: &str,
    ) -> Result<(), PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        let links = state.linked_pull_requests(session_id)?;
        if let Some(link) = links
            .iter()
            .find(|link| pull_request_summary(link).is_some_and(|watch| watch.id == id))
        {
            state.stop_link_watch(&self.storage, session_id, &link.pull_request)?;
        } else {
            self.remove_workflow_watch(&mut state, session_id, id)?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct WorkflowAnswer {
    pub(crate) watch: Option<ServerWatchSummary>,
    pub(crate) completed: Option<Details>,
    pub(crate) candidates: Vec<Run>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct WorkflowWatch {
    pub(crate) target: Target,
    pub(crate) summary: ServerWatchSummary,
    pub(crate) deadline: Option<SessionTimestamp>,
    pub(crate) ended: bool,
    pub(crate) delivery: Delivery<WorkflowUpdate>,
    failures: Vec<u64>,
    approvals: Vec<String>,
    refused: u32,
}

/// Bound the text a matrix build or many environments can add to a report.
fn listed_names<'a>(names: impl ExactSizeIterator<Item = &'a str>) -> String {
    const LIMIT: usize = 20;
    let more = names.len().saturating_sub(LIMIT);
    let mut listed = names.take(LIMIT).collect::<Vec<_>>().join(", ");
    if more > 0 {
        listed.push_str(&format!(" and {more} more"));
    }
    listed
}

impl WorkflowWatch {
    pub(crate) fn new(target: Target, deadline: SessionTimestamp) -> Self {
        let (description, url, status) = match &target {
            Target::Run { repo, id, attempt } => (
                format!("{} run {id}", repo.repository),
                Some(repo.run_url(*id)),
                attempt.map_or_else(
                    || "Waiting for run".into(),
                    |number| format!("Waiting for attempt {number}"),
                ),
            ),
            Target::Search { repo, filter } => (
                format!(
                    "{} · {} · {}",
                    repo.repository,
                    filter.workflow.as_deref().unwrap_or_default(),
                    filter
                        .branch
                        .as_ref()
                        .or(filter.head_sha.as_ref())
                        .map_or("", String::as_str)
                ),
                None,
                "Waiting for a matching run".into(),
            ),
        };
        Self {
            target,
            summary: ServerWatchSummary {
                id: String::new(),
                kind: WatchKind::WorkflowRun,
                description,
                url,
                status,
                started_at: SessionTimestamp(0),
            },
            deadline: Some(deadline),
            ended: false,
            delivery: Delivery::default(),
            failures: vec![],
            approvals: vec![],
            refused: 0,
        }
    }

    pub(super) fn holding(&self) -> Option<WatchSummary> {
        (!self.ended).then(|| WatchSummary {
            kind: WatchKind::WorkflowRun,
            subagent: false,
            description: format!(
                "Watching {} · {}",
                self.summary.description, self.summary.status
            ),
            started_at: self.summary.started_at,
        })
    }

    /// A branch search already waiting for its next run retains its original
    /// lower bound and deadline when asked for again.
    fn same_target(&self, other: &Self) -> bool {
        if self.ended {
            return false;
        }
        match (&self.target, &other.target) {
            (Target::Search { repo, filter }, Target::Search { repo: b, filter: f }) => {
                repo == b
                    && filter.workflow == f.workflow
                    && filter.branch == f.branch
                    && filter.head_sha == f.head_sha
                    && filter.event == f.event
            }
            _ => self.target == other.target,
        }
    }

    /// Persist the identity even when fetching jobs or deployments failed.
    pub(crate) fn pin(&mut self, run: &Run) {
        let repo = match &self.target {
            Target::Run { repo, .. } | Target::Search { repo, .. } => repo.clone(),
        };
        self.target = Target::Run {
            repo: repo.clone(),
            id: run.id,
            attempt: Some(run.attempt),
        };
        self.deadline = None;
        self.summary.description = format!(
            "{} · {} #{} · {} · attempt {}",
            repo.repository,
            run.name,
            run.id,
            run.branch.as_deref().unwrap_or("detached"),
            run.attempt
        );
        self.summary.url = Some(run.url.clone());
        self.summary.status = run.status.replace('_', " ");
    }

    /// An existing failure is part of the initial status. Pending approvals
    /// still need a person, even if they predate registration.
    pub(crate) fn baseline(&mut self, details: &Details) {
        self.failures = details
            .jobs
            .iter()
            .filter(|job| job.failed())
            .map(|job| job.id)
            .collect();
        self.observe(details);
    }

    pub(crate) fn observe(&mut self, details: &Details) {
        let run = &details.run;
        self.pin(run);
        self.reset_refusals();
        let failed = details
            .jobs
            .iter()
            .filter(|job| job.failed())
            .collect::<Vec<_>>();
        let new_failure = failed.iter().any(|job| !self.failures.contains(&job.id));
        let approval = details
            .approvals
            .iter()
            .any(|name| !self.approvals.contains(name));
        self.failures = failed.iter().map(|job| job.id).collect();
        self.approvals.clone_from(&details.approvals);
        self.ended = run.completed();
        let count = details
            .jobs
            .iter()
            .filter(|job| job.status == "completed")
            .count();
        self.summary.status = if self.ended {
            run.conclusion
                .clone()
                .unwrap_or_else(|| "completed".to_owned())
        } else if !self.approvals.is_empty() {
            format!(
                "Approval required for {}",
                listed_names(self.approvals.iter().map(String::as_str))
            )
        } else {
            format!(
                "{} · {count} of {} jobs complete",
                run.status.replace('_', " "),
                details.jobs.len()
            )
        };
        if !self.ended && !failed.is_empty() {
            self.summary
                .status
                .push_str(&format!(" · {} failed", failed.len()));
        }
        if !(self.ended || new_failure || approval) {
            return;
        }
        let mut news = format!(
            "{} · {}\n{}\n{}",
            self.summary.description, run.head_sha, run.url, self.summary.status
        );
        if !failed.is_empty() {
            let names = listed_names(failed.iter().map(|job| job.name.as_str()));
            news.push_str(&format!("\nFailed jobs: {names}"));
        }
        let status = match run.conclusion.as_deref() {
            Some("cancelled") => WatchOutcomeStatus::Stopped,
            Some("success" | "neutral" | "skipped") => WatchOutcomeStatus::Completed,
            _ if self.ended || new_failure => WatchOutcomeStatus::Failed,
            _ => WatchOutcomeStatus::Updated,
        };
        self.tell(status, news);
    }

    fn tell(&mut self, status: WatchOutcomeStatus, news: String) {
        // Each observation describes all current failures and approvals, so
        // keep just the latest behind any already being handed to a provider.
        self.delivery.owed.truncate(self.delivery.handed);
        self.delivery.push(WorkflowUpdate {
            description: self.summary.description.clone(),
            status,
            news,
            ended: self.ended,
        });
    }

    pub(crate) fn stop_with(&mut self, reason: &str) {
        self.ended = true;
        self.tell(
            WatchOutcomeStatus::Stopped,
            format!("{} · {reason}", self.summary.description),
        );
    }

    pub(crate) fn refused(&mut self, limit: u32) {
        self.refused += 1;
        if self.refused >= limit {
            self.stop_with("GitHub repeatedly refused access to this run.")
        }
    }

    pub(crate) fn reset_refusals(&mut self) {
        self.refused = 0;
    }
}

impl SessionStore {
    pub(crate) fn begin_workflow_watch(
        &self,
        session_id: SessionId,
        mut watch: WorkflowWatch,
        peer: Option<&str>,
    ) -> Result<ServerWatchSummary, WatchRefused> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .refuse_work_past_ceiling(session_id, peer.map(Asker::Peer), &self.settings)
            .map_err(WatchRefused::PastCeiling)?;
        state
            .may_hold_links(session_id)
            .map_err(PullRequestLinkError::HoldsNone)?;
        self.storage
            .running()
            .map_err(|_| PullRequestLinkError::Storage)?;
        state.note_heard(session_id, peer);
        let started = state.next_timestamp();
        let record = state
            .sessions
            .get_mut(&session_id)
            .ok_or(PullRequestLinkError::Storage)?;
        let held = &mut record.server_watches.workflows;
        if let Some(existing) = held.iter().find(|item| item.same_target(&watch)) {
            return Ok(existing.summary.clone());
        }
        watch.summary.started_at = started;
        watch.summary.id = format!("run-{}", started.0);
        let summary = watch.summary.clone();
        held.push(watch);
        state.sync_server_watches(&self.storage, session_id);
        state.tell_server_watcher(ServerWatchNotice::WorkflowStarted);
        Ok(summary)
    }

    pub(crate) fn stop_workflow_watch(
        &self,
        session_id: SessionId,
        id: &str,
    ) -> Result<bool, PullRequestLinkError> {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .may_hold_links(session_id)
            .map_err(PullRequestLinkError::HoldsNone)?;
        self.remove_workflow_watch(&mut state, session_id, id)
    }

    fn remove_workflow_watch(
        &self,
        state: &mut super::SessionStoreState,
        session_id: SessionId,
        id: &str,
    ) -> Result<bool, PullRequestLinkError> {
        self.storage
            .running()
            .map_err(|_| PullRequestLinkError::Storage)?;
        let watches = &mut state
            .sessions
            .get_mut(&session_id)
            .ok_or(PullRequestLinkError::Storage)?
            .server_watches
            .workflows;
        let before = watches.len();
        watches.retain(|watch| watch.summary.id != id);
        if watches.len() == before {
            return Ok(false);
        }
        state.sync_server_watches(&self.storage, session_id);
        Ok(true)
    }

    pub(crate) fn workflow_deadline(&self) -> Option<SessionTimestamp> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .sessions
            .values()
            .flat_map(|record| &record.server_watches.workflows)
            .filter(|item| !item.ended)
            .filter_map(|item| item.deadline)
            .min()
    }

    pub(crate) fn watched_workflows(&self) -> Vec<(SessionId, WorkflowWatch)> {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state
            .sessions
            .iter()
            .filter(|(id, record)| {
                !record.server_watches.workflows.is_empty() && state.peers_read(**id)
            })
            .flat_map(|(id, record)| {
                record
                    .server_watches
                    .workflows
                    .iter()
                    .filter(|item| !item.ended)
                    .map(|item| {
                        let mut poll = item.clone();
                        poll.delivery = Delivery::default();
                        (*id, poll)
                    })
            })
            .collect()
    }

    pub(crate) fn land_workflows(&self, session_id: SessionId, findings: Vec<WorkflowWatch>) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if !state.peers_read(session_id) {
            return;
        }
        let Some(record) = state.sessions.get_mut(&session_id) else {
            return;
        };
        let held = &mut record.server_watches.workflows;
        let mut changed = false;
        for mut next in findings {
            let Some(at) = held
                .iter()
                .position(|item| item.summary.id == next.summary.id && !item.ended)
            else {
                continue;
            };
            // Stopping and re-registering while the network read ran must
            // never resurrect a stale target. Delivery can advance meanwhile.
            let update = next.delivery.owed.pop();
            next.delivery = held[at].delivery.clone();
            if let Some(update) = update {
                next.tell(update.status, update.news);
            }
            if held[at] == next {
                continue;
            }
            changed = true;
            // Two searches, or a search and an explicit watch, may converge
            // on the same attempt, even one that completed between sweeps.
            if held.iter().enumerate().any(|(i, item)| {
                i != at && item.target == next.target && matches!(item.target, Target::Run { .. })
            }) {
                held.remove(at);
            } else {
                held[at] = next;
            }
        }
        if changed {
            state.sync_server_watches(&self.storage, session_id);
        }
    }
}
