//! A pull request Watch (ADR-0111): what one remembers of the pull request
//! it follows, and [`evaluate`], which reads a fresh look at that pull request
//! against it and answers what is news. It is a function of what it is given
//! alone — no clock, no host, no Session — so every rule of what wakes an
//! Agent, and what never does twice, is told by a test.
//!
//! What a Watch finds when it starts is its baseline, remembered and not
//! told: checks that had failed, a conflict that stood, a removal from the
//! merge queue. Comments need none, as they are told by when they were
//! written. Checks still running as it started are the exception, since what
//! they came to by the first read is news.
//!
//! [`reads`] reads a pull request as this module looks at one, and
//! [`closing`] which pull requests a shell command merges or closes.

pub(crate) mod closing;
pub(crate) mod reads;
#[cfg(test)]
mod tests;

use std::{collections::HashSet, time::Duration};

use serde::{Deserialize, Serialize};

use super::held::millis;
use crate::protocol::{
    PullRequestCheck, PullRequestCheckState, PullRequestMergeability, PullRequestWatchUntil,
    SessionTimestamp,
};

/// How many wakes in a row may be for comments alone: past it a Watch ends,
/// so an Agent and a bot answering one another stop.
pub(crate) const COMMENT_WAKES: u32 = 10;
/// How long a head may go with no check reported before its Agent is told
/// none was.
pub(crate) const NO_CHECKS_AFTER: Duration = Duration::from_secs(15 * 60);

/// How often a Server looks at the pull requests its Sessions watch, each
/// injectable so a test sees it pass in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PullRequestWatchTimings {
    /// How often every watched pull request is looked at. Checks take
    /// minutes, and a look more often spends a rate limit for nothing.
    pub sweep: Duration,
    /// How long after everything said on one was read it is read again
    /// though its fingerprint shows nothing new, as an edit within a review's
    /// thread never does.
    pub reread: Duration,
    /// As long, where no fingerprint of it can be read.
    pub unfingerprinted_reread: Duration,
    /// How long after waking an Agent first fails it is tried again, doubling
    /// with each that follows.
    pub wake_backoff: Duration,
}

impl Default for PullRequestWatchTimings {
    fn default() -> Self {
        Self {
            sweep: Duration::from_secs(2 * 60),
            reread: Duration::from_secs(30 * 60),
            unfingerprinted_reread: Duration::from_secs(10 * 60),
            wake_backoff: Duration::from_secs(30),
        }
    }
}

/// How a check of a pull request's head commit stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CheckStatus {
    Pending,
    Success,
    Failure,
    Cancelled,
    Skipped,
    Neutral,
    /// It waits on a person: a maintainer must approve its workflow, say.
    ActionRequired,
}

/// One check of a pull request's head commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WatchedCheck {
    pub(crate) name: String,
    pub(crate) status: CheckStatus,
    pub(crate) url: Option<String>,
    /// Whether the pull request cannot merge without it.
    pub(crate) required: bool,
    /// What the host knows it by, for one that is a check run.
    pub(crate) run: Option<CheckRun>,
}

/// A check run by its number on its host, and the workflow run it is a job
/// of, where it is one's: its number is then the job's too.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CheckRun {
    pub(crate) id: u64,
    pub(crate) workflow_run: Option<u64>,
}

impl From<WatchedCheck> for PullRequestCheck {
    fn from(check: WatchedCheck) -> Self {
        Self {
            state: match check.status {
                CheckStatus::Pending => PullRequestCheckState::Pending,
                CheckStatus::Success => PullRequestCheckState::Success,
                CheckStatus::Failure => PullRequestCheckState::Failure,
                CheckStatus::Cancelled => PullRequestCheckState::Cancelled,
                CheckStatus::Skipped => PullRequestCheckState::Skipped,
                CheckStatus::Neutral => PullRequestCheckState::Neutral,
                CheckStatus::ActionRequired => PullRequestCheckState::ActionRequired,
            },
            name: check.name,
            url: check.url,
            required: check.required,
        }
    }
}

impl WatchedCheck {
    pub(crate) fn failed(&self) -> bool {
        matches!(self.status, CheckStatus::Failure | CheckStatus::Cancelled)
    }

    fn pending(&self) -> bool {
        self.status == CheckStatus::Pending
    }

    fn waits_on_a_person(&self) -> bool {
        self.status == CheckStatus::ActionRequired
    }

    /// The workflow run it is a job of, by the run's URL, which a GitHub
    /// Actions job's extends: their names need not match.
    fn workflow_run(&self) -> Option<&str> {
        workflow_run(self.url.as_deref()?)
    }

    /// What tells one approval waited for from another.
    fn approval_key(&self) -> &str {
        self.workflow_run().unwrap_or(&self.name)
    }
}

/// The workflow run's URL `url` begins with, where it names one.
fn workflow_run(url: &str) -> Option<&str> {
    const RUNS: &str = "/actions/runs/";
    let digits = url.rfind(RUNS)? + RUNS.len();
    let length = url[digits..].bytes().take_while(u8::is_ascii_digit).count();
    (length > 0).then(|| &url[..digits + length])
}

/// Something somebody said on a pull request: a comment, a review, or a
/// reply in a review's thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Remark {
    pub(crate) id: String,
    pub(crate) author: Option<String>,
    pub(crate) body: String,
    pub(crate) created_at: SessionTimestamp,
    pub(crate) edited_at: Option<SessionTimestamp>,
    pub(crate) url: Option<String>,
    /// The file it is on, for one in a review's thread.
    pub(crate) path: Option<String>,
    /// What a review decided, in the host's word.
    pub(crate) review_state: Option<String>,
}

impl Remark {
    /// When it last said something new.
    pub(crate) fn active_at(&self) -> SessionTimestamp {
        self.edited_at.unwrap_or(self.created_at)
    }

    /// Whether it is CodeRabbit saying only that it has begun a review it
    /// was asked for, which it later edits into what came of it.
    fn acknowledges_a_review(&self) -> bool {
        let login = self.author.as_deref().unwrap_or_default();
        let login = login.to_ascii_lowercase();
        if login.strip_suffix("[bot]").unwrap_or(&login) != "coderabbitai" {
            return false;
        }
        const REPLY: &str = "<!-- This is an auto-generated reply by CodeRabbit -->";
        let body = &self.body[..self.body.floor_char_boundary(1_000)];
        let Some((_, after)) = body.split_once(REPLY) else {
            return false;
        };
        after.split("<summary>").skip(1).any(|summary| {
            let Some((title, rest)) = summary.split_once("</summary>") else {
                return false;
            };
            let title = title.trim_start_matches(|character: char| {
                !character.is_alphabetic() && character != '<'
            });
            if title != "Action performed" && title != "Actions performed" {
                return false;
            }
            let mut rest = rest.trim_start();
            for tag in ["<dl>", "<dd>", "<br>"] {
                rest = rest.strip_prefix(tag).unwrap_or(rest).trim_start();
            }
            rest.starts_with("Review triggered.") || rest.starts_with("Full review triggered.")
        })
    }
}

/// A pull request's removal from its merge queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueRemoval {
    pub(crate) id: String,
    pub(crate) removed_at: SessionTimestamp,
    pub(crate) reason: Option<String>,
}

/// An open pull request as one read of it found it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WatchedPullRequest {
    /// The commit its head stands at, where the read said.
    pub(crate) head_sha: Option<String>,
    pub(crate) checks: Vec<WatchedCheck>,
    /// Whether the host could not say which workflows wait for approval: the
    /// checks read then neither prove a success nor that there are none.
    pub(crate) approvals_unread: bool,
    pub(crate) mergeability: PullRequestMergeability,
    /// Whether its branch must be brought up to date with its base to merge;
    /// `None` where the host is still working it out.
    pub(crate) rebase_required: Option<bool>,
    pub(crate) queue_removal: Option<QueueRemoval>,
    pub(crate) author: Option<String>,
    /// Whom the credential it was read with speaks for: the Agent's own
    /// voice there.
    pub(crate) viewer: Option<String>,
}

/// What a Watch's first read is still to take in as it found it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Baseline {
    All,
    /// All but the checks was taken in, which the read could not be trusted
    /// to show.
    Checks,
}

/// What was last seen of removals from the merge queue.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SeenQueueRemoval {
    /// Nothing was read yet.
    #[default]
    Unread,
    None,
    Seen(String),
}

/// What a Watch remembers of its pull request, kept as JSON in storage.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct PullRequestWatch {
    /// When it started, by which one Watch of a pull request is told from
    /// the next.
    pub(crate) started_at: SessionTimestamp,
    pub(crate) until: PullRequestWatchUntil,
    #[serde(default)]
    pub(crate) head_sha: Option<String>,
    /// The checks told of as failed, by name.
    #[serde(default)]
    pub(crate) failed_checks: Vec<String>,
    /// Whether the checks that gate a merge were last seen passed, and which
    /// those were.
    #[serde(default)]
    pub(crate) passed: bool,
    #[serde(default)]
    pub(crate) passed_checks: Vec<String>,
    /// One more wake is owed once every check has finished, while any are
    /// named: those still pending as the required ones passed, or the failed
    /// ones while a failure keeps the gate from passing.
    #[serde(default)]
    pub(crate) owed_checks: Vec<String>,
    /// The approvals waited for, by [`WatchedCheck::approval_key`].
    #[serde(default)]
    pub(crate) awaiting_approval: Vec<String>,
    /// Whether the Agent was told that checks of this head wait for approval.
    #[serde(default)]
    pub(crate) approval_announced: bool,
    /// Up to when remarks were told of, and which were at that very moment,
    /// as a host stamps them to the second.
    pub(crate) remarks_through: SessionTimestamp,
    /// Whether anything said was yet read. Until it is, `remarks_through` is
    /// when the Watch started, which [`Self::start_on_the_hosts_clock`] puts
    /// as the host would.
    #[serde(default)]
    pub(crate) remarks_read: bool,
    #[serde(default)]
    pub(crate) remark_ids: Vec<String>,
    #[serde(default)]
    pub(crate) conflicting: bool,
    #[serde(default)]
    pub(crate) rebase_required: Option<bool>,
    #[serde(default)]
    pub(crate) queue_removal: SeenQueueRemoval,
    /// How many wakes in a row were for remarks alone.
    #[serde(default)]
    pub(crate) wakes: u32,
    #[serde(default)]
    pub(crate) awaiting_baseline: Option<Baseline>,
    /// Since when its head has been seen with no check, until one is or the
    /// Agent is told none was.
    #[serde(default)]
    pub(crate) checks_awaited_since: Option<SessionTimestamp>,
    /// Whether checks of its head still run; `None` until a read says.
    #[serde(default)]
    pub(crate) checks_pending: Option<bool>,
}

impl PullRequestWatch {
    /// A Watch starting at `now`, going on from `ended`, the last of this
    /// pull request, so it tells nothing of checks or conflicts that one told
    /// already. `checks_pending` is whether checks were seen running just
    /// now: what they come to is news, the first read's included.
    pub(crate) fn starting(
        now: SessionTimestamp,
        until: PullRequestWatchUntil,
        ended: Option<&Self>,
        checks_pending: bool,
    ) -> Self {
        let fresh = Self {
            started_at: now,
            until,
            head_sha: None,
            failed_checks: Vec::new(),
            passed: false,
            passed_checks: Vec::new(),
            owed_checks: Vec::new(),
            awaiting_approval: Vec::new(),
            approval_announced: false,
            remarks_through: whole_second(now),
            remarks_read: false,
            remark_ids: Vec::new(),
            conflicting: false,
            rebase_required: None,
            queue_removal: SeenQueueRemoval::Unread,
            wakes: 0,
            awaiting_baseline: Some(Baseline::All),
            checks_awaited_since: None,
            checks_pending: checks_pending.then_some(true),
        };
        let Some(ended) = ended else {
            return fresh;
        };
        Self {
            head_sha: ended.head_sha.clone(),
            failed_checks: ended.failed_checks.clone(),
            passed: ended.passed,
            passed_checks: ended.passed_checks.clone(),
            owed_checks: ended.owed_checks.clone(),
            awaiting_approval: ended.awaiting_approval.clone(),
            approval_announced: ended.approval_announced,
            conflicting: ended.conflicting,
            rebase_required: ended.rebase_required,
            awaiting_baseline: ended.awaiting_baseline,
            checks_awaited_since: ended.checks_awaited_since,
            ..fresh
        }
    }

    /// Puts when it started as the host stamps what is said there, `started`,
    /// until anything said was read: this Server's own clock may stand well
    /// apart from the host's, and one ahead of it would take what was said
    /// since for old, and never tell of it.
    pub(crate) fn start_on_the_hosts_clock(&mut self, started: SessionTimestamp) {
        if !self.remarks_read {
            self.remarks_through = whole_second(started);
        }
    }

    /// Whether it holds its Session Monitoring: checks run or are yet to be
    /// read, or it was asked to wait for the merge itself.
    pub(crate) fn holds(&self) -> bool {
        self.checks_pending != Some(false) || self.until == PullRequestWatchUntil::Merged
    }
}

/// The second `at` falls in, as a host stamps it: what is said in the second
/// a Watch starts in counts as said since, as told once too often is better
/// than never.
fn whole_second(at: SessionTimestamp) -> SessionTimestamp {
    SessionTimestamp(at.0 / 1_000 * 1_000)
}

/// One thing that became of a watched pull request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum WatchChange {
    ChecksFailed(Vec<WatchedCheck>),
    /// Every check that gates a merge passed: `required` where some are
    /// required, and otherwise every check there is.
    ChecksPassed {
        count: usize,
        required: bool,
    },
    /// Every check has finished, with some still failing.
    ChecksFinished {
        passed: usize,
        failing: Vec<WatchedCheck>,
    },
    ChecksAwaitingApproval(Vec<WatchedCheck>),
    Remarks(Vec<Remark>),
    NoChecks {
        minutes: u64,
    },
    Conflicting,
    NeedsRebase,
    MergeQueueRemoved {
        reason: Option<String>,
    },
}

/// What [`evaluate`] found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WatchReading {
    /// What is news, or nothing.
    pub(crate) changes: Vec<WatchChange>,
    /// What the Watch remembers from here on.
    pub(crate) next: PullRequestWatch,
    /// Whether it has woken for remarks alone as often as it may, and ends.
    pub(crate) exhausted: bool,
}

fn names<'a>(checks: impl IntoIterator<Item = &'a WatchedCheck>) -> Vec<String> {
    checks.into_iter().map(|check| check.name.clone()).collect()
}

/// Reads `read`, an open pull request as it stands at `now`, and `remarks`,
/// everything said on it — `None` where that was not read, or not whole —
/// against what `watch` remembers.
pub(crate) fn evaluate(
    watch: &PullRequestWatch,
    read: &WatchedPullRequest,
    remarks: Option<&[Remark]>,
    now: SessionTimestamp,
) -> WatchReading {
    let mut changes = Vec::new();
    let mut next = watch.clone();
    // A read with no head says nothing of a push, so the last known stands.
    next.head_sha = read.head_sha.clone().or_else(|| watch.head_sha.clone());
    let head_moved = watch.head_sha.is_some() && next.head_sha != watch.head_sha;
    evaluate_checks(watch, read, now, head_moved, &mut next, &mut changes);
    evaluate_remarks(watch, read, remarks, &mut next, &mut changes);
    evaluate_merging(watch, read, head_moved, &mut next, &mut changes);
    let comments_only = !changes.is_empty()
        && changes
            .iter()
            .all(|change| matches!(change, WatchChange::Remarks(_)));
    let progress = head_moved || (!changes.is_empty() && !comments_only);
    next.wakes = if progress { 0 } else { watch.wakes } + u32::from(comments_only);
    WatchReading {
        exhausted: comments_only && next.wakes >= COMMENT_WAKES,
        changes,
        next,
    }
}

/// What became of the checks, on `next` — which holds `watch` as it was, but
/// for its head.
fn evaluate_checks(
    watch: &PullRequestWatch,
    read: &WatchedPullRequest,
    now: SessionTimestamp,
    head_moved: bool,
    next: &mut PullRequestWatch,
    changes: &mut Vec<WatchChange>,
) {
    let baseline = watch.awaiting_baseline.is_some() && !head_moved;
    let seen_running = watch.checks_pending == Some(true);
    if head_moved {
        // What was told of one commit's checks says nothing of another's.
        next.failed_checks.clear();
        next.passed = false;
        next.passed_checks.clear();
        next.owed_checks.clear();
        next.awaiting_approval.clear();
        next.approval_announced = false;
    }
    let mut pending = !head_moved
        && watch
            .checks_pending
            .unwrap_or(watch.checks_awaited_since.is_some());
    let unread = read.approvals_unread;
    let checks = &read.checks;
    let failed = checks
        .iter()
        .filter(|check| check.failed())
        .cloned()
        .collect::<Vec<_>>();
    let failed_before = next.failed_checks.clone();
    let newly_failed = failed
        .iter()
        .filter(|check| !failed_before.contains(&check.name))
        .cloned()
        .collect::<Vec<_>>();
    let any_new_failure = !newly_failed.is_empty();
    // A host may list none where it could not read them, so none listed
    // leaves what was known.
    if !checks.is_empty() {
        // One waiting for approval waits on a person, as a review does: only
        // what runs is pending. A baseline not yet finished keeps what was
        // seen running as the Watch started, for the read that finishes it.
        pending = checks.iter().any(WatchedCheck::pending) || (baseline && unread && seen_running);
        if any_new_failure && (!baseline || seen_running) {
            changes.push(WatchChange::ChecksFailed(newly_failed));
        }
        let awaiting = checks
            .iter()
            .filter(|check| check.waits_on_a_person())
            .cloned()
            .collect::<Vec<_>>();
        if !next.approval_announced && !awaiting.is_empty() {
            if !baseline {
                changes.push(WatchChange::ChecksAwaitingApproval(awaiting.clone()));
            }
            next.approval_announced = true;
        }
        next.failed_checks = names(&failed);
        next.awaiting_approval = approvals_awaited(checks, &awaiting, &next.awaiting_approval);
    }

    let required = checks
        .iter()
        .filter(|check| check.required)
        .collect::<Vec<_>>();
    let any_required = !required.is_empty();
    let gate = if any_required {
        required
    } else {
        checks.iter().collect()
    };
    let passed_now = next.awaiting_approval.is_empty()
        && gate.iter().all(|check| !check.pending() && !check.failed());
    if !checks.is_empty() && !(unread && passed_now) {
        let gate_names = names(gate.iter().copied());
        // A check may start and finish between two reads, so a name new to
        // the gate is news of its own.
        let gate_grew = gate_names
            .iter()
            .any(|name| !next.passed_checks.contains(name));
        let owed_before = std::mem::take(&mut next.owed_checks);
        // Only what was pending as the gate passed is owed, so what other
        // checks do later never wakes. One since required is the gate's news.
        let owed = if passed_now && next.passed {
            names(
                checks
                    .iter()
                    .filter(|check| !check.required && owed_before.contains(&check.name)),
            )
        } else {
            Vec::new()
        };
        let settled = failed.is_empty()
            && next.awaiting_approval.is_empty()
            && !checks.iter().any(WatchedCheck::pending);
        next.owed_checks.clone_from(&owed);
        if passed_now && (!next.passed || gate_grew) {
            // Checks seen running as the Watch started that have since
            // settled are news; but they may have been optional ones alone,
            // so the gate's having passed says nothing by itself.
            if !baseline || (seen_running && settled) {
                changes.push(WatchChange::ChecksPassed {
                    count: gate.len(),
                    required: any_required,
                });
            }
            next.owed_checks = if any_required {
                names(
                    checks
                        .iter()
                        .filter(|check| !check.required && check.pending()),
                )
            } else {
                Vec::new()
            };
        } else if settled && !owed.is_empty() {
            changes.push(WatchChange::ChecksPassed {
                count: checks.len(),
                required: false,
            });
            next.owed_checks.clear();
        } else if gate.iter().any(|check| check.failed()) {
            // A gate that failed never passes, so one wake is owed once every
            // check has finished where others still ran, or one that had
            // failed ran again. Which are named matters to nothing but that
            // some are.
            let rerun = failed_before
                .iter()
                .any(|name| !next.failed_checks.contains(name));
            let running = unread
                || !next.awaiting_approval.is_empty()
                || checks
                    .iter()
                    .any(|check| check.pending() || check.waits_on_a_person());
            if running {
                if !owed_before.is_empty() || rerun || any_new_failure {
                    next.owed_checks.clone_from(&next.failed_checks);
                }
            } else if !owed_before.is_empty() || rerun {
                changes.push(WatchChange::ChecksFinished {
                    passed: checks
                        .iter()
                        .filter(|check| check.status == CheckStatus::Success)
                        .count(),
                    failing: failed,
                });
            }
        }
        next.passed = passed_now;
        next.passed_checks = if !passed_now {
            Vec::new()
        } else if any_required {
            gate_names
        } else {
            // With none required the names told add up, so a list of checks
            // that varies from read to read wakes for none twice.
            let mut told = std::mem::take(&mut next.passed_checks);
            for name in gate_names {
                if !told.contains(&name) {
                    told.push(name);
                }
            }
            told
        };
    }

    // A host registers checks some time after a push, so a head never seen
    // with any waits a while for them.
    let awaited = if head_moved || watch.awaiting_baseline == Some(Baseline::All) {
        Some(now)
    } else {
        watch.checks_awaited_since
    };
    next.checks_awaited_since = awaited.filter(|_| checks.is_empty());
    if let Some(since) = next.checks_awaited_since {
        let waited = now.0.saturating_sub(since.0);
        if !unread && waited >= millis(NO_CHECKS_AFTER) {
            changes.push(WatchChange::NoChecks {
                minutes: (waited + 30_000) / 60_000,
            });
            next.checks_awaited_since = None;
            pending = false;
        } else {
            pending = true;
        }
    }
    next.checks_pending = Some(pending);
    // A read that could not be trusted to show the checks leaves them for
    // the next to take in.
    next.awaiting_baseline = (baseline
        && (unread || (read.head_sha.is_none() && checks.is_empty())))
    .then_some(Baseline::Checks);
}

/// The approvals waited for once `checks` are seen, of which `awaiting` are
/// those waiting now and `before` those waited for until here: a host may
/// leave a workflow out of one read, so each is waited for until its jobs are
/// seen to finish.
fn approvals_awaited(
    checks: &[WatchedCheck],
    awaiting: &[WatchedCheck],
    before: &[String],
) -> Vec<String> {
    let mut awaited = Vec::<String>::new();
    for check in awaiting {
        let key = check.approval_key();
        if !awaited.iter().any(|held| held == key) {
            awaited.push(key.to_owned());
        }
    }
    // GitHub shows one job of a name for all its runs, so one seen pending
    // may hide another in the run waited for. One another service runs, by
    // its URL, cannot; one with no URL might.
    let jobs_pending = checks
        .iter()
        .any(|check| check.pending() && (check.url.is_none() || check.workflow_run().is_some()));
    let finished = if jobs_pending {
        HashSet::new()
    } else {
        checks
            .iter()
            .filter(|check| !check.pending() && !check.waits_on_a_person())
            .filter_map(WatchedCheck::workflow_run)
            .collect::<HashSet<_>>()
    };
    let name_unfinished = |name: &str| {
        let mut matching = checks.iter().filter(|check| check.name == name).peekable();
        matching.peek().is_none()
            || matching.any(|check| check.pending() || check.waits_on_a_person())
    };
    for key in before {
        let waits = if workflow_run(key) == Some(key) {
            !finished.contains(key.as_str())
        } else {
            name_unfinished(key)
        };
        if waits && !awaited.contains(key) {
            awaited.push(key.clone());
        }
    }
    awaited
}

/// What was said since `watch` last told of any, by anybody but the Agent.
fn evaluate_remarks(
    watch: &PullRequestWatch,
    read: &WatchedPullRequest,
    remarks: Option<&[Remark]>,
    next: &mut PullRequestWatch,
    changes: &mut Vec<WatchChange>,
) {
    next.remarks_read |= remarks.is_some();
    let own = read.viewer.as_ref().or(read.author.as_ref());
    let through = watch.remarks_through;
    let fresh = remarks
        .unwrap_or_default()
        .iter()
        .filter(|remark| {
            let at = remark.active_at();
            let unseen = at > through || (at == through && !watch.remark_ids.contains(&remark.id));
            let by_the_agent = remark
                .author
                .as_ref()
                .zip(own)
                .is_some_and(|(author, own)| author.eq_ignore_ascii_case(own));
            unseen && !by_the_agent
        })
        .collect::<Vec<_>>();
    if let Some(latest) = fresh.iter().map(|remark| remark.active_at()).max() {
        if latest > through {
            next.remark_ids.clear();
        }
        next.remarks_through = latest;
        next.remark_ids.extend(
            fresh
                .iter()
                .filter(|remark| remark.active_at() == latest)
                .map(|remark| remark.id.clone()),
        );
    }
    let told = fresh
        .into_iter()
        .filter(|remark| !remark.acknowledges_a_review())
        .cloned()
        .collect::<Vec<_>>();
    if !told.is_empty() {
        changes.push(WatchChange::Remarks(told));
    }
}

/// What became of its standing to merge: a conflict, a rebase wanted, or its
/// removal from the merge queue.
fn evaluate_merging(
    watch: &PullRequestWatch,
    read: &WatchedPullRequest,
    head_moved: bool,
    next: &mut PullRequestWatch,
    changes: &mut Vec<WatchChange>,
) {
    let baseline = watch.awaiting_baseline == Some(Baseline::All);
    // As a failed check is, a conflict a push did not resolve is news of the
    // new head.
    let told_conflict = !head_moved && watch.conflicting;
    let conflicting = read.mergeability == PullRequestMergeability::Conflicting;
    if !baseline && conflicting && !told_conflict {
        changes.push(WatchChange::Conflicting);
    }
    // Only an answer clears one: a host works it out afresh after a push.
    next.conflicting = match read.mergeability {
        PullRequestMergeability::Conflicting => true,
        PullRequestMergeability::Mergeable => false,
        PullRequestMergeability::Computing | PullRequestMergeability::Unknown => told_conflict,
    };
    let told_rebase = !head_moved && watch.rebase_required == Some(true);
    if !baseline && read.rebase_required == Some(true) && !told_rebase {
        changes.push(WatchChange::NeedsRebase);
    }
    next.rebase_required = read.rebase_required.or(watch.rebase_required);

    // A queue checks a commit of its own, so the head stays green once it
    // lets go of the pull request. Past the first read removals are told
    // apart by id; on it, by whether they came since the Watch started, put as
    // the host stamps them.
    if let Some(removal) = &read.queue_removal {
        let unseen = match &watch.queue_removal {
            SeenQueueRemoval::Unread => removal.removed_at >= watch.remarks_through,
            SeenQueueRemoval::None => true,
            SeenQueueRemoval::Seen(seen) => *seen != removal.id,
        };
        // Merging takes it off the queue too, a moment before it reads as
        // merged.
        if unseen && !merged_off_the_queue(removal) {
            changes.push(WatchChange::MergeQueueRemoved {
                reason: removal.reason.clone(),
            });
        }
        next.queue_removal = SeenQueueRemoval::Seen(removal.id.clone());
    } else if watch.queue_removal == SeenQueueRemoval::Unread {
        next.queue_removal = SeenQueueRemoval::None;
    }
}

fn merged_off_the_queue(removal: &QueueRemoval) -> bool {
    removal
        .reason
        .as_deref()
        .is_some_and(|reason| reason.eq_ignore_ascii_case("merged"))
}
