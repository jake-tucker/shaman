//! What a Server does to a Worktree's branch at its user's asking, and the
//! words written for it (ADR-0011, ADR-0109): a commit, a push and a pull
//! request stacked into one action whose progress is followed as it runs, its
//! Git hooks' own output among it, and the commit message and pull request
//! draft an Errand writes.
//!
//! Everything here crosses a Pairing, so it is held to ADR-0078: every enum
//! an answer carries reads a kind it does not know as `Unknown`, and every
//! field added after a type's first release is defaulted.

use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize};

use crate::{PullRequestRef, SessionId, SessionTimestamp};

/// Where a Server writes a commit message for what a Worktree has changed.
pub const GIT_GENERATE_COMMIT_MESSAGE_PATH: &str = "/v1/git/generate-commit-message";
/// Where a Server writes a pull request's title and description.
pub const GIT_GENERATE_PR_DRAFT_PATH: &str = "/v1/git/generate-pr-draft";
/// Where a Server begins a stacked git action.
pub const GIT_STACKED_ACTIONS_PATH: &str = "/v1/git/stacked-actions";
/// Where a Server streams a stacked git action's progress.
pub const GIT_STACKED_ACTION_EVENTS_PATH: &str = "/v1/git/stacked-actions/{action_id}/events";
/// Where a Server cancels a stacked git action.
pub const GIT_STACKED_ACTION_CANCEL_PATH: &str = "/v1/git/stacked-actions/{action_id}/cancel";

/// The event each [`GitActionEvent`] travels as.
pub const GIT_ACTION_EVENT: &str = "git_action";

/// The path `GIT_STACKED_ACTION_EVENTS_PATH` names for `action_id`.
pub fn git_stacked_action_events_path(action_id: GitActionId) -> String {
    GIT_STACKED_ACTION_EVENTS_PATH.replace("{action_id}", &action_id.to_string())
}

/// The path `GIT_STACKED_ACTION_CANCEL_PATH` names for `action_id`.
pub fn git_stacked_action_cancel_path(action_id: GitActionId) -> String {
    GIT_STACKED_ACTION_CANCEL_PATH.replace("{action_id}", &action_id.to_string())
}

/// The identity of one stacked git action, for as long as its Server keeps
/// what it came to.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct GitActionId(pub uuid::Uuid);

impl Default for GitActionId {
    fn default() -> Self {
        Self(uuid::Uuid::new_v4())
    }
}

impl std::fmt::Display for GitActionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// What a stacked git action does, in order.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum GitStackedAction {
    Commit,
    Push,
    /// Pushes first where the branch was never pushed, or has commits that
    /// were not.
    CreatePr,
    CommitPush,
    CommitPushPr,
    /// An action this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl GitStackedAction {
    pub fn commits(self) -> bool {
        matches!(self, Self::Commit | Self::CommitPush | Self::CommitPushPr)
    }

    /// Whether it pushes whatever the branch's upstream has.
    pub fn pushes(self) -> bool {
        matches!(self, Self::Push | Self::CommitPush | Self::CommitPushPr)
    }

    pub fn creates_pull_request(self) -> bool {
        matches!(self, Self::CreatePr | Self::CommitPushPr)
    }
}

/// One step of a stacked git action.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum GitActionPhase {
    /// A new branch is made where the Worktree stands.
    Branch,
    Commit,
    Push,
    Pr,
    /// A phase this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Which of its outputs a Git hook wrote a line on.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum GitHookStream {
    Stdout,
    Stderr,
    /// An output this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Why a stacked git action was refused, or stopped part way.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum GitActionErrorKind {
    /// Another action runs in the same Worktree.
    ActionAlreadyRunning,
    /// Sessions work in the Worktree, which the error names.
    SessionsWorking,
    /// What was asked cannot be done as asked: an action this Server does not
    /// know, a new branch without a commit, or a path that names no change.
    InvalidRequest,
    /// The directory is in no Worktree Git can act in.
    NoWorktree,
    /// Nothing is changed to commit.
    NothingToCommit,
    /// Files are left in conflict, or a merge is under way that the files
    /// asked for alone cannot conclude.
    Conflicted,
    /// The Worktree is on no branch.
    DetachedHead,
    /// A pull request was asked for of the very branch it would merge into.
    OnBaseBranch,
    /// The Worktree was moved by something else while the action ran, or stands
    /// elsewhere than whoever asked for it expected.
    WorktreeMoved,
    /// A Git hook refused, as its output says.
    HookFailed,
    /// The push was refused: the branch there has commits this one does not,
    /// or may not be pushed to.
    PushRejected,
    /// Pushes from the branch go nowhere.
    NotPushable,
    /// The Forge Host refused the pull request, or could not be asked.
    ForgeRefused,
    TimedOut,
    Cancelled,
    /// Git failed, as the error's message says.
    GitFailed,
    /// No such action is kept here.
    ActionNotFound,
    /// A reason this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// A Session whose work keeps its Worktree from being committed or switched.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkingWorktreeSession {
    pub session_id: SessionId,
    pub title: String,
}

/// Why a stacked git action, or the copy written for one, was refused or
/// stopped, in words a person reads.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitActionError {
    pub kind: GitActionErrorKind,
    pub message: String,
    /// The Sessions at work in the Worktree, where they are why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub working_sessions: Vec<WorkingWorktreeSession>,
}

impl GitActionError {
    pub fn new(kind: GitActionErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            working_sessions: Vec::new(),
        }
    }
}

impl std::fmt::Display for GitActionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for GitActionError {}

/// A [`GitActionError`] where this reader can read it, and `None` where a
/// newer Server gave one in a shape this reader was built without, so the
/// error it stands in is still read (ADR-0078).
pub(crate) fn readable_git_action_error<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<GitActionError>>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|error| serde_json::from_value(error).ok()))
}

/// What `POST /v1/git/stacked-actions` is asked: an action on the branch the
/// Worktree `directory` is in has checked out.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StackedGitActionRequest {
    pub directory: PathBuf,
    pub action: GitStackedAction,
    /// The Session it is asked from, whose work what is written describes,
    /// and which a pull request created is linked to where it is a top-level
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Whether to make a new branch for the commit first. It is made where the
    /// Worktree stands, with nothing checked out, so no `post-checkout` hook
    /// runs.
    #[serde(default)]
    pub feature_branch: bool,
    /// The only files to commit, each by its path from the Worktree's root;
    /// where absent, everything changed is committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_paths: Option<Vec<String>>,
    #[serde(default)]
    pub draft: bool,
    /// The branch a pull request merges into, where not the one the branch
    /// was made from, or else the Repository's default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// The commit message, where not one to be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_body: Option<String>,
    /// The branch checked out, and the commit it stood at, as whoever asks was
    /// shown them: an action asked of any other is refused as
    /// [`GitActionErrorKind::WorktreeMoved`] before anything is done. Neither
    /// is looked at where absent (added at protocol 145).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<String>,
    /// The files whoever asks was shown are committed, or as many of them as
    /// there is room for, each by its path from the Worktree's root: where one
    /// of them changed and would not be in the commit, none is made. It adds
    /// nothing to what is committed (added at protocol 145).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_files: Option<Vec<String>>,
}

/// The most bytes of paths [`StackedGitActionRequest::expected_files`] takes:
/// a request is refused past 64 KiB, what is written of the commit and its
/// pull request among it.
pub const EXPECTED_FILES_BYTES: usize = 16 * 1024;

/// What `POST /v1/git/stacked-actions` answers: the action now under way, to
/// be followed and cancelled by its id.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct StackedGitActionStarted {
    pub action_id: GitActionId,
}

/// What `GET /v1/git/stacked-actions/{action_id}/events` asks: the events
/// past `after_seq`, where the follower heard any before. Without it, every
/// event still kept is replayed.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitActionEventsQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
}

/// Whether copy was written by an Errand, and where it was not, why.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CopyProvenance {
    pub generated_by_errand: bool,
    /// Why no Errand wrote it, where none did: it then says only what Git
    /// does of the change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
}

/// The branch a stacked git action made.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitBranchOutcome {
    pub name: String,
}

/// The commit a stacked git action made.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitCommitOutcome {
    pub sha: String,
    pub subject: String,
    /// How its message was come by, where the request gave none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<CopyProvenance>,
    /// Why what is staged was not brought up to the commit, where it was not,
    /// and what to run to bring it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_problem: Option<String>,
}

/// Where a stacked git action pushed the branch.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitPushOutcome {
    /// The remote's name, or a fork's URL with no credential in it.
    pub remote: String,
    /// The branch there.
    pub branch: String,
    pub sha: String,
    /// Whether the branch there stood at the commit already.
    #[serde(default)]
    pub up_to_date: bool,
}

/// The pull request a stacked git action opened.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitPullRequestOutcome {
    pub pull_request: PullRequestRef,
    pub url: String,
    pub title: String,
    pub base_branch: String,
    #[serde(default)]
    pub is_draft: bool,
    /// Whether the branch had one open already, which was left as it was.
    #[serde(default)]
    pub already_open: bool,
    /// Whether the Session it was asked from links it.
    #[serde(default)]
    pub linked: bool,
    /// How its title and description were come by, where the request gave
    /// neither or only one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy: Option<CopyProvenance>,
}

/// What a stacked git action came to, phase by phase. What a phase did stands
/// whatever became of those after it, so an action that stopped part way is
/// tried again from the phase that failed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitActionOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<GitBranchOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<GitCommitOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<GitPushOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<GitPullRequestOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_phase: Option<GitActionPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<GitActionError>,
}

/// One thing that happened as a stacked git action ran.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitActionEventKind {
    ActionStarted {
        action: GitStackedAction,
        /// The phases it will run, in order; a push before a pull request only
        /// where one proves needed.
        phases: Vec<GitActionPhase>,
    },
    PhaseStarted {
        phase: GitActionPhase,
    },
    HookStarted {
        hook: String,
    },
    /// One line a Git hook wrote, with no control sequences or credentials in
    /// it.
    HookOutput {
        stream: GitHookStream,
        text: String,
    },
    HookFinished {
        hook: String,
        exit_code: i64,
    },
    ActionFinished {
        outcome: Box<GitActionOutcome>,
    },
    ActionFailed {
        outcome: Box<GitActionOutcome>,
    },
    /// An event this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl GitActionEventKind {
    /// Whether it is the last an action ever tells.
    pub fn ends(&self) -> bool {
        matches!(
            self,
            Self::ActionFinished { .. } | Self::ActionFailed { .. }
        )
    }
}

/// One event of a stacked git action, numbered from 1 in the order it
/// happened. Where numbers are missing from a replay, the hook output between
/// was let go of.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GitActionEvent {
    pub seq: u64,
    pub at: SessionTimestamp,
    pub event: GitActionEventKind,
}

/// What `POST /v1/git/generate-commit-message` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GenerateCommitMessageRequest {
    pub directory: PathBuf,
    /// The Session whose work the commit is of, where it is of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The only files the commit is to hold, as a stacked action names them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_paths: Option<Vec<String>>,
    /// Whether to name a new branch for the commit too.
    #[serde(default)]
    pub feature_branch: bool,
}

/// A commit message for what a Worktree has changed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GeneratedCommitMessage {
    pub subject: String,
    #[serde(default)]
    pub body: String,
    /// A name for a new branch, where one was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(flatten)]
    pub provenance: CopyProvenance,
}

/// What `POST /v1/git/generate-pr-draft` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GeneratePullRequestDraftRequest {
    pub directory: PathBuf,
    /// The Session whose work the pull request is of, where it is of one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// The branch it merges into, as a stacked action names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

/// A pull request's title and description, written from its commits.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct GeneratedPullRequestDraft {
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// The branch it was written against.
    pub base_branch: String,
    /// The Repository's pull request template it follows, where it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(flatten)]
    pub provenance: CopyProvenance,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_git_action_kind_reads_one_it_does_not_know_as_unknown() {
        assert_eq!(
            serde_json::from_str::<GitStackedAction>("\"rebase\"").unwrap(),
            GitStackedAction::Unknown
        );
        assert_eq!(
            serde_json::from_str::<GitActionPhase>("\"tag\"").unwrap(),
            GitActionPhase::Unknown
        );
        assert_eq!(
            serde_json::from_str::<GitActionErrorKind>("\"haunted\"").unwrap(),
            GitActionErrorKind::Unknown
        );
        assert_eq!(
            serde_json::from_str::<GitHookStream>("\"syslog\"").unwrap(),
            GitHookStream::Unknown
        );
        assert_eq!(
            serde_json::from_str::<GitActionEventKind>(r#"{"kind":"hook_paused","hook":"x"}"#)
                .unwrap(),
            GitActionEventKind::Unknown
        );
    }

    #[test]
    fn what_generated_copy_says_of_itself_stands_beside_it() {
        let draft = GeneratedCommitMessage {
            subject: "Fix it".into(),
            body: String::new(),
            branch: None,
            provenance: CopyProvenance {
                generated_by_errand: false,
                fallback_reason: Some("the Provider did not answer in time".into()),
            },
        };
        assert_eq!(
            serde_json::to_value(&draft).unwrap(),
            serde_json::json!({
                "subject": "Fix it",
                "body": "",
                "generated_by_errand": false,
                "fallback_reason": "the Provider did not answer in time",
            })
        );
    }
}
