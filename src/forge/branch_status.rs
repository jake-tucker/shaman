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

/// One branch of one Repository.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BranchKey {
    pub repository: RepositoryId,
    pub branch: String,
}

impl BranchKey {
    pub fn new(repository: &RepositoryId, branch: &str) -> Self {
        Self {
            repository: repository.clone(),
            branch: branch.to_owned(),
        }
    }
}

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

    /// What was last read of `branch`.
    pub fn cached(&self, branch: &BranchKey) -> Option<BranchPullRequestStatus> {
        lock(&self.state)
            .branches
            .get(branch)
            .map(|entry| entry.status.clone())
    }

    /// Whether `branch` is due to be read again: never read, or past the
    /// time its last read set.
    pub fn is_due(&self, branch: &BranchKey) -> bool {
        let now = self.clock.now();
        lock(&self.state)
            .branches
            .get(branch)
            .is_none_or(|entry| entry.due_at <= now)
    }

    /// Whether the last read of `branch` failed and its backoff has yet to
    /// pass: however its branch moves, its Forge is not asked again till then.
    pub fn is_backing_off(&self, branch: &BranchKey) -> bool {
        let now = self.clock.now();
        lock(&self.state)
            .branches
            .get(branch)
            .is_some_and(|entry| entry.failures != 0 && entry.due_at > now)
    }

    /// Records that `branch` has `pull_request`, as just read, answering its
    /// status and whether a reader sees it changed.
    pub fn record_read(
        &self,
        branch: &BranchKey,
        pull_request: Option<BranchPullRequest>,
    ) -> (BranchPullRequestStatus, bool) {
        let fresh_for = match pull_request
            .as_ref()
            .map(|pull_request| pull_request.snapshot.state)
        {
            Some(PullRequestState::Open | PullRequestState::Unknown) => self.timings.open,
            Some(PullRequestState::Merged | PullRequestState::Closed) | None => {
                self.timings.settled
            }
        };
        let now = self.clock.now();
        self.record(branch, pull_request, None, now, later(now, fresh_for), 0)
    }

    /// Records that a read of `branch` failed as `error` says, keeping what
    /// was last read of its pull request, answering its status and whether a
    /// reader sees it changed.
    pub fn record_failure(
        &self,
        branch: &BranchKey,
        error: &ForgeError,
    ) -> (BranchPullRequestStatus, bool) {
        let now = self.clock.now();
        let (previous, failures) = lock(&self.state)
            .branches
            .get(branch)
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
        let failures = failures.saturating_add(1);
        self.record(branch, previous, Some(error.kind), now, due_at, failures)
    }

    fn record(
        &self,
        branch: &BranchKey,
        pull_request: Option<BranchPullRequest>,
        problem: Option<ForgeErrorKind>,
        now: SessionTimestamp,
        due_at: SessionTimestamp,
        failures: u32,
    ) -> (BranchPullRequestStatus, bool) {
        let status = BranchPullRequestStatus {
            repository_id: branch.repository.clone(),
            branch: branch.branch.clone(),
            pull_request,
            checked_at: now,
            problem: problem.map(Box::new),
        };
        let entry = Entry {
            status: status.clone(),
            due_at,
            failures,
        };
        let before = lock(&self.state).branches.insert(branch.clone(), entry);
        let changed = before.is_none_or(|before| differs(&before.status, &status));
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
        let branch = |name| BranchKey::new(&RepositoryId("r".into()), name);
        assert!(statuses.is_due(&branch("open")));
        let (_, changed) = statuses.record_read(
            &branch("open"),
            Some(pull_request(PullRequestState::Open, 1)),
        );
        assert!(changed);
        statuses.record_read(&branch("none"), None);
        manual.advance(Duration::from_secs(59));
        assert!(!statuses.is_due(&branch("open")));
        manual.advance(Duration::from_secs(1));
        assert!(statuses.is_due(&branch("open")));
        assert!(!statuses.is_due(&branch("none")));
        manual.advance(Duration::from_secs(4 * 60));
        assert!(statuses.is_due(&branch("none")));
        // Read again, saying the same but for when: nothing to announce.
        let (_, changed) = statuses.record_read(
            &branch("open"),
            Some(pull_request(PullRequestState::Open, 2)),
        );
        assert!(!changed);
        let (_, changed) = statuses.record_read(
            &branch("open"),
            Some(pull_request(PullRequestState::Merged, 3)),
        );
        assert!(changed);
    }

    #[test]
    fn a_failed_read_keeps_what_was_read_and_backs_off() {
        let (clock, manual) = ServerClock::manual();
        let statuses = BranchStatuses::new(clock, BranchStatusTimings::default());
        let branch = |name| BranchKey::new(&RepositoryId("r".into()), name);
        statuses.record_read(&branch("b"), Some(pull_request(PullRequestState::Open, 1)));
        let silent = ForgeError::new(ForgeErrorKind::UpstreamUnavailable, "silent");
        let (status, changed) = statuses.record_failure(&branch("b"), &silent);
        assert!(changed);
        assert!(status.pull_request.is_some());
        assert!(statuses.is_backing_off(&branch("b")));
        assert!(!statuses.is_backing_off(&branch("never read")));
        manual.advance(Duration::from_secs(30));
        assert!(statuses.is_due(&branch("b")));
        assert!(!statuses.is_backing_off(&branch("b")));
        statuses.record_failure(&branch("b"), &silent);
        manual.advance(Duration::from_secs(30));
        assert!(!statuses.is_due(&branch("b")));
        manual.advance(Duration::from_secs(30));
        assert!(statuses.is_due(&branch("b")));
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
