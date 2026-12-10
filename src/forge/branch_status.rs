//! Which pull request each Repository's branch has, as this Server last read
//! it of the Forge (ADR-0109): kept in memory alone, apart from Checkout
//! State, which stays local Git state. A branch whose pull request is open is
//! read again after a minute, one with none or a merged or closed one after
//! five, and one whose read failed after a backoff that doubles to five
//! minutes — or until its host's rate limit lifts, where that is later.
//! What a reader sees of a branch is announced only where it changed.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use super::{
    ForgeError,
    held::{after as later, lock},
};
use crate::{
    clock::ServerClock,
    protocol::{
        BranchPullRequest, BranchPullRequestStatus, CheckoutId, ForgeErrorKind, PullRequestState,
        RepositoryId, SessionTimestamp,
    },
};

/// How long a branch's pull request is believed before it is read again,
/// and how long a Worktree counts as one someone is looking at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BranchStatusTimings {
    /// For a branch whose pull request is open.
    pub open: Duration,
    /// For a branch with none, or a merged or closed one.
    pub settled: Duration,
    /// After a first failed read, doubling with each that follows.
    pub first_backoff: Duration,
    /// The longest a failed read is waited out.
    pub longest_backoff: Duration,
    /// How long after its status was last asked a Worktree counts as one
    /// someone is looking at, whose branch is read again as its ref moves.
    pub observed: Duration,
}

impl Default for BranchStatusTimings {
    fn default() -> Self {
        Self {
            open: Duration::from_secs(60),
            settled: Duration::from_secs(5 * 60),
            first_backoff: Duration::from_secs(30),
            longest_backoff: Duration::from_secs(5 * 60),
            observed: Duration::from_secs(5 * 60),
        }
    }
}

type BranchKey = (RepositoryId, String);

struct Entry {
    status: BranchPullRequestStatus,
    /// When it is next read, but where a reader forces it.
    due_at: SessionTimestamp,
    /// How many reads in a row have failed.
    failures: u32,
}

#[derive(Default)]
struct State {
    branches: HashMap<BranchKey, Entry>,
    /// When each Worktree's status was last asked.
    observed: HashMap<CheckoutId, SessionTimestamp>,
}

/// Every branch's pull request, as last read.
#[derive(Clone)]
pub struct BranchStatuses {
    state: Arc<Mutex<State>>,
    clock: ServerClock,
    timings: BranchStatusTimings,
}

/// Whether `before` and `after` say different things to a reader: when
/// either was read, and when its pull request was synced, aside.
fn differs(before: &BranchPullRequestStatus, after: &BranchPullRequestStatus) -> bool {
    let seen = |status: &BranchPullRequestStatus| {
        let mut seen = status.clone();
        seen.checked_at = SessionTimestamp(0);
        if let Some(pull_request) = &mut seen.pull_request {
            pull_request.snapshot.synced_at = SessionTimestamp(0);
        }
        seen
    };
    seen(before) != seen(after)
}

impl BranchStatuses {
    pub fn new(clock: ServerClock, timings: BranchStatusTimings) -> Self {
        Self {
            state: Arc::default(),
            clock,
            timings,
        }
    }

    /// What was last read of `branch` of `repository`.
    pub fn cached(
        &self,
        repository: &RepositoryId,
        branch: &str,
    ) -> Option<BranchPullRequestStatus> {
        lock(&self.state)
            .branches
            .get(&(repository.clone(), branch.to_owned()))
            .map(|entry| entry.status.clone())
    }

    /// Whether `branch` of `repository` is due to be read again: never read,
    /// or past the time its last read set.
    pub fn is_due(&self, repository: &RepositoryId, branch: &str) -> bool {
        let now = self.clock.now();
        lock(&self.state)
            .branches
            .get(&(repository.clone(), branch.to_owned()))
            .is_none_or(|entry| entry.due_at <= now)
    }

    /// Records that `branch` of `repository` has `pull_request`, as just
    /// read, answering its status and whether a reader sees it changed.
    pub fn record_read(
        &self,
        repository: &RepositoryId,
        branch: &str,
        pull_request: Option<BranchPullRequest>,
    ) -> (BranchPullRequestStatus, bool) {
        let now = self.clock.now();
        let fresh_for = match pull_request
            .as_ref()
            .map(|pull_request| pull_request.snapshot.state)
        {
            Some(PullRequestState::Open | PullRequestState::Unknown) => self.timings.open,
            Some(PullRequestState::Merged | PullRequestState::Closed) | None => {
                self.timings.settled
            }
        };
        let status = BranchPullRequestStatus {
            repository_id: repository.clone(),
            branch: branch.to_owned(),
            pull_request,
            checked_at: now,
            problem: None,
        };
        self.record(status, later(now, fresh_for), 0)
    }

    /// Records that a read of `branch` of `repository` failed as `error`
    /// says, keeping what was last read of its pull request, answering its
    /// status and whether a reader sees it changed.
    pub fn record_failure(
        &self,
        repository: &RepositoryId,
        branch: &str,
        error: &ForgeError,
    ) -> (BranchPullRequestStatus, bool) {
        let now = self.clock.now();
        let (previous, failures) = lock(&self.state)
            .branches
            .get(&(repository.clone(), branch.to_owned()))
            .map_or((None, 0), |entry| {
                (entry.status.pull_request.clone(), entry.failures)
            });
        let backoff = self
            .timings
            .first_backoff
            .saturating_mul(2u32.saturating_pow(failures.min(16)))
            .min(self.timings.longest_backoff);
        let mut due_at = later(now, backoff);
        if let ForgeErrorKind::RateLimited {
            retry_at: Some(retry_at),
            ..
        } = error.kind
        {
            due_at = due_at.max(retry_at);
        }
        let status = BranchPullRequestStatus {
            repository_id: repository.clone(),
            branch: branch.to_owned(),
            pull_request: previous,
            checked_at: now,
            problem: Some(Box::new(error.kind)),
        };
        self.record(status, due_at, failures.saturating_add(1))
    }

    fn record(
        &self,
        status: BranchPullRequestStatus,
        due_at: SessionTimestamp,
        failures: u32,
    ) -> (BranchPullRequestStatus, bool) {
        let mut state = lock(&self.state);
        let key = (status.repository_id.clone(), status.branch.clone());
        let changed = state
            .branches
            .get(&key)
            .is_none_or(|entry| differs(&entry.status, &status));
        state.branches.insert(
            key,
            Entry {
                status: status.clone(),
                due_at,
                failures,
            },
        );
        (status, changed)
    }

    /// Notes that someone asked how the Worktree `checkout` stands now.
    pub fn observe(&self, checkout: &CheckoutId) {
        let now = self.clock.now();
        lock(&self.state).observed.insert(checkout.clone(), now);
    }

    /// Whether someone asked how the Worktree `checkout` stands lately.
    pub fn recently_observed(&self, checkout: &CheckoutId) -> bool {
        let now = self.clock.now();
        let window = self.timings.observed;
        let mut state = lock(&self.state);
        state.observed.retain(|_, at| later(*at, window) > now);
        state.observed.contains_key(checkout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        ForgeKind, PullRequestChecksState, PullRequestMergeability, PullRequestRef,
        PullRequestReviewDecision, PullRequestSnapshot,
    };

    fn pull_request(state: PullRequestState, synced: u64) -> BranchPullRequest {
        BranchPullRequest {
            pull_request: PullRequestRef {
                forge: ForgeKind::GitHub,
                host: "github.com".into(),
                repository: "o/r".into(),
                number: 1,
            },
            url: "https://github.com/o/r/pull/1".into(),
            head_sha: "abc".into(),
            snapshot: PullRequestSnapshot {
                state,
                is_draft: false,
                title: "T".into(),
                head_branch: "b".into(),
                base_branch: "main".into(),
                author: None,
                checks_state: PullRequestChecksState::None,
                review_decision: PullRequestReviewDecision::None,
                mergeability: PullRequestMergeability::Mergeable,
                additions: 0,
                deletions: 0,
                changed_files: 0,
                updated_at: SessionTimestamp(1),
                synced_at: SessionTimestamp(synced),
            },
        }
    }

    #[test]
    fn an_open_pull_request_is_read_again_after_a_minute_and_none_after_five() {
        let (clock, manual) = ServerClock::manual();
        let statuses = BranchStatuses::new(clock, BranchStatusTimings::default());
        let repository = RepositoryId("r".into());
        assert!(statuses.is_due(&repository, "open"));
        let (_, changed) = statuses.record_read(
            &repository,
            "open",
            Some(pull_request(PullRequestState::Open, 1)),
        );
        assert!(changed);
        statuses.record_read(&repository, "none", None);
        manual.advance(Duration::from_secs(59));
        assert!(!statuses.is_due(&repository, "open"));
        manual.advance(Duration::from_secs(1));
        assert!(statuses.is_due(&repository, "open"));
        assert!(!statuses.is_due(&repository, "none"));
        manual.advance(Duration::from_secs(4 * 60));
        assert!(statuses.is_due(&repository, "none"));
        // Read again, saying the same but for when: nothing to announce.
        let (_, changed) = statuses.record_read(
            &repository,
            "open",
            Some(pull_request(PullRequestState::Open, 2)),
        );
        assert!(!changed);
        let (_, changed) = statuses.record_read(
            &repository,
            "open",
            Some(pull_request(PullRequestState::Merged, 3)),
        );
        assert!(changed);
    }

    #[test]
    fn a_failed_read_keeps_what_was_read_and_backs_off() {
        let (clock, manual) = ServerClock::manual();
        let statuses = BranchStatuses::new(clock, BranchStatusTimings::default());
        let repository = RepositoryId("r".into());
        statuses.record_read(
            &repository,
            "b",
            Some(pull_request(PullRequestState::Open, 1)),
        );
        let silent = ForgeError::new(ForgeErrorKind::UpstreamUnavailable, "silent");
        let (status, changed) = statuses.record_failure(&repository, "b", &silent);
        assert!(changed);
        assert!(status.pull_request.is_some());
        manual.advance(Duration::from_secs(30));
        assert!(statuses.is_due(&repository, "b"));
        statuses.record_failure(&repository, "b", &silent);
        manual.advance(Duration::from_secs(30));
        assert!(!statuses.is_due(&repository, "b"));
        manual.advance(Duration::from_secs(30));
        assert!(statuses.is_due(&repository, "b"));
    }

    #[test]
    fn a_worktree_looked_at_lately_counts_for_five_minutes() {
        let (clock, manual) = ServerClock::manual();
        let statuses = BranchStatuses::new(clock, BranchStatusTimings::default());
        let checkout = CheckoutId("c".into());
        assert!(!statuses.recently_observed(&checkout));
        statuses.observe(&checkout);
        manual.advance(Duration::from_secs(299));
        assert!(statuses.recently_observed(&checkout));
        manual.advance(Duration::from_secs(1));
        assert!(!statuses.recently_observed(&checkout));
    }
}
