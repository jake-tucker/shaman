//! What a Server says of the Issue Trackers it reaches (ADR-0110): the Issue
//! Scopes its Workspaces derive, the issues within them, what may be done to
//! each, the Issue Links its Sessions hold, and the Saved Views its user
//! keeps — as its own Clients and its Peers read them alike.
//!
//! Nothing here assumes GitHub. An issue is named by opaque strings —
//! `(tracker, host, site, scope, key)` — and shown by its `display_key`; its
//! state is a category beside the tracker's own name for it, moved only by
//! naming one of the states its detail offers; what may be done is said in
//! three layers (what the tracker offers, what this viewer may do to this
//! issue, and whether its scope is writable from this Server at all); and
//! every refusal says its kind in [`IssueErrorKind`], apart from a Forge's.
//! Each enum a Server answers with reads a kind it does not know as its
//! `Unknown`, so a tracker added later reaches an older Peer as one it cannot
//! act on rather than a refusal to read the answer (ADR-0078).

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::{PullRequestState, SessionId, SessionTimestamp, WorkspaceId};

/// The Issue Scopes a Server's Workspaces derive, and the URLs its trackers
/// recognise.
pub const ISSUE_SCOPES_PATH: &str = "/v1/issues/scopes";
/// Lists issues across Issue Scopes.
pub const ISSUE_LIST_PATH: &str = "/v1/issues/list";
/// Reads which issue a URL names, where a tracker recognises it.
pub const ISSUE_RESOLVE_URL_PATH: &str = "/v1/issues/resolve-url";
/// Reads one issue whole.
pub const ISSUE_DETAIL_PATH: &str = "/v1/issues/detail";
/// Reads how several issues stand now, as a Session's Issue Links are shown.
pub const ISSUE_STATUSES_PATH: &str = "/v1/issues/statuses";
/// Reads an issue's older comments.
pub const ISSUE_COMMENTS_LIST_PATH: &str = "/v1/issues/comments/list";
/// Reads whom an issue may be assigned to and which labels it may carry.
pub const ISSUE_CANDIDATES_PATH: &str = "/v1/issues/candidates";
/// Reads the templates an Issue Scope offers new issues.
pub const ISSUE_TEMPLATES_PATH: &str = "/v1/issues/templates";
/// Files a new issue.
pub const ISSUE_CREATE_PATH: &str = "/v1/issues/create";
/// Changes an issue's title, body, labels or assignees.
pub const ISSUE_UPDATE_PATH: &str = "/v1/issues/update";
/// Moves an issue to one of the states its detail offers.
pub const ISSUE_STATE_PATH: &str = "/v1/issues/state";
/// Comments on an issue.
pub const ISSUE_COMMENTS_PATH: &str = "/v1/issues/comments";
/// Adds or takes away a reaction, on an issue or one of its comments.
pub const ISSUE_REACTIONS_PATH: &str = "/v1/issues/reactions";
/// Reads which of the Server's Sessions link each of several issues.
pub const ISSUE_LINKED_SESSIONS_PATH: &str = "/v1/issues/linked-sessions";
/// Lists, and adds to, the Server's Saved Views.
pub const ISSUE_SAVED_VIEWS_PATH: &str = "/v1/issues/saved-views";
/// One Saved View, which is replaced or removed there.
pub const ISSUE_SAVED_VIEW_PATH: &str = "/v1/issues/saved-views/{view_id}";
/// A Session's Issue Links, which are added and removed there.
pub const SESSION_ISSUES_PATH: &str = "/v1/sessions/{session_id}/issues";

/// The most a Session's first Turn carries of the bodies of the issues it was
/// started from, all of them together: one past its share is cut short, and
/// says so.
pub const ISSUE_PREAMBLE_BODY_BYTES: usize = 8 * 1024;

/// The most issues one Session is started from, one named twice counted once:
/// each is read as it begins, and its first Turn tells of them all. More are
/// refused.
pub const MAX_ISSUES_STARTED_FROM: usize = 20;

/// Which Issue Tracker an issue lives in: modelled apart from any Forge, so
/// a Repository on one host may track its issues in another system.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
pub enum IssueTrackerKind {
    /// GitHub Issues, on `github.com`, a `*.ghe.com` host, or a GitHub
    /// Enterprise Server.
    #[serde(rename = "github")]
    GitHub,
    /// A tracker this build does not know, from a side newer than it.
    #[serde(other, rename = "unknown")]
    Unknown,
}

impl IssueTrackerKind {
    /// The tracker's name, as storage and the wire spell it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Unknown => "unknown",
        }
    }

    /// The one way the tracker's issue `key` is spelled, however a person or
    /// an Agent wrote it: GitHub's number in plain digits, so `#12`, `+12` and
    /// `012` are all `12`. A key that is none of the tracker's is only
    /// trimmed, for the tracker itself to refuse.
    fn canonical_key(self, key: &str) -> String {
        let key = key.trim();
        match self {
            Self::GitHub => {
                let digits = key.strip_prefix('#').unwrap_or(key);
                let digits = digits.strip_prefix('+').unwrap_or(digits);
                if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return key.to_owned();
                }
                match digits.trim_start_matches('0') {
                    "" => "0".to_owned(),
                    number => number.to_owned(),
                }
            }
            Self::Unknown => key.to_owned(),
        }
    }

    /// The tracker `name` spells, where this build knows it.
    pub fn parse(name: &str) -> Self {
        match name {
            "github" => Self::GitHub,
            _ => Self::Unknown,
        }
    }
}

/// Where an issue lives, in the tracker's own opaque terms: the tracker, the
/// host it is reached at, the site within that host where the tracker has
/// tenants (empty for GitHub), the Issue Scope holding it (`owner/repo` on
/// GitHub, a project key elsewhere), and its key within that scope (`123` on
/// GitHub, `ENG-123` elsewhere).
///
/// Two references to the same issue are equal once [`Self::normalized`]:
/// host, site and scope compare without case, and the key as its tracker
/// spells it.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueRef {
    pub tracker: IssueTrackerKind,
    pub host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub site: String,
    pub scope: String,
    pub key: String,
    /// The Tracker Connection the issue is reached through, where its
    /// tracker is reached through one rather than a Forge Host. No GitHub
    /// issue carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
}

impl IssueRef {
    /// The reference as every comparison and the Session database read it:
    /// host, site and scope lower-cased and trimmed, and the key spelled the
    /// one way its tracker spells it.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            tracker: self.tracker,
            host: self.host.trim().to_ascii_lowercase(),
            site: self.site.trim().to_ascii_lowercase(),
            scope: self.scope.trim().to_ascii_lowercase(),
            key: self.tracker.canonical_key(&self.key),
            connection_id: self.connection_id.clone(),
        }
    }

    /// Whether `other` names the same issue.
    pub fn same_issue(&self, other: &Self) -> bool {
        let (left, right) = (self.normalized(), other.normalized());
        left.tracker == right.tracker
            && left.host == right.host
            && left.site == right.site
            && left.scope == right.scope
            && left.key == right.key
    }

    /// The Issue Scope holding the issue.
    pub fn scope_ref(&self) -> IssueScopeRef {
        IssueScopeRef {
            tracker: self.tracker,
            host: self.host.clone(),
            site: self.site.clone(),
            scope: self.scope.clone(),
            connection_id: self.connection_id.clone(),
        }
    }
}

/// An Issue Scope, by the coordinates an [`IssueRef`] names it with.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueScopeRef {
    pub tracker: IssueTrackerKind,
    pub host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub site: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
}

impl IssueScopeRef {
    /// The scope as comparisons read it: host, site and scope lower-cased.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            tracker: self.tracker,
            host: self.host.trim().to_ascii_lowercase(),
            site: self.site.trim().to_ascii_lowercase(),
            scope: self.scope.trim().to_ascii_lowercase(),
            connection_id: self.connection_id.clone(),
        }
    }

    /// The issue `key` within the scope.
    pub fn issue(&self, key: impl Into<String>) -> IssueRef {
        IssueRef {
            tracker: self.tracker,
            host: self.host.clone(),
            site: self.site.clone(),
            scope: self.scope.clone(),
            key: key.into(),
            connection_id: self.connection_id.clone(),
        }
    }
}

/// Which side of open and closed a state stands on, whatever its tracker
/// calls it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueStateCategory {
    Open,
    Closed,
    /// A category this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// How an issue stands: its category, the tracker's own name for its state,
/// and why it was closed where it was and its tracker says.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueState {
    pub category: IssueStateCategory,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
}

/// One state an issue may be moved to, in its tracker's workflow order: what
/// `POST /v1/issues/state` is asked by name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueStateOption {
    pub name: String,
    pub category: IssueStateCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
    /// Whether the issue stands in it now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub current: bool,
}

/// Someone a tracker knows: an author, an assignee, a commenter. `id` is the
/// tracker's opaque identity for them — never an e-mail address — and
/// `login` the handle it shows.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueUser {
    pub id: String,
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
}

/// Someone an issue may be assigned to: whom `POST /v1/issues/candidates`
/// answers, by the same opaque identity an assignee carries.
pub type IssueAssigneeCandidate = IssueUser;

/// A label, as its tracker shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLabel {
    pub name: String,
    /// Its colour, six hex digits, where its tracker gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// What a tracker offers at all, whoever asks.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueCapabilities {
    #[serde(default)]
    pub labels: bool,
    #[serde(default)]
    pub assignees: bool,
    #[serde(default)]
    pub reactions: bool,
    #[serde(default)]
    pub comments: bool,
    #[serde(default)]
    pub templates: bool,
    /// Whether an issue's body may be edited as the text it was written in.
    #[serde(default)]
    pub rich_text_edit: bool,
    /// Whether whom an issue may be assigned to is searched for by the
    /// tracker, rather than listed whole.
    #[serde(default)]
    pub assignee_search: bool,
    /// Whether the tracker supports parent/child issue hierarchies.
    #[serde(default)]
    pub sub_issues: bool,
    /// Whether the tracker supports native blocking dependencies between issues.
    #[serde(default)]
    pub dependencies: bool,
}

/// What this viewer may do to one issue.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueViewerPermissions {
    #[serde(default)]
    pub can_edit: bool,
    #[serde(default)]
    pub can_comment: bool,
    #[serde(default)]
    pub can_set_state: bool,
    #[serde(default)]
    pub can_label: bool,
    #[serde(default)]
    pub can_assign: bool,
    #[serde(default)]
    pub can_react: bool,
    #[serde(default)]
    pub can_edit_relationships: bool,
}

/// A direct relative, without recursively expanding its relationships.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueBrief {
    pub issue: IssueRef,
    pub display_key: String,
    pub title: String,
    pub state: IssueState,
    pub url: String,
}

/// One direct child, in the order its parent keeps.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ChildIssue {
    pub child: IssueBrief,
    #[serde(default)]
    pub labels_truncated: bool,
    #[serde(default)]
    pub assignees_truncated: bool,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    #[serde(default)]
    pub open_blocker_count: Option<u64>,
}

/// Native relationships. Missing collections and counts are unknown.
/// Lists carry only the parent and count. Details can carry all three collections.
#[derive(Clone, Default, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueRelationships {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "readable_issue_error"
    )]
    pub error: Option<Box<IssueErrorKind>>,
    #[serde(default)]
    pub parent_known: bool,
    #[serde(default)]
    pub parent: Option<IssueBrief>,
    #[serde(default)]
    pub open_blocker_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<ChildIssue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<Vec<IssueBrief>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking: Option<Vec<IssueBrief>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub next_cursors: BTreeMap<String, String>,
}

/// One issue as a listing shows it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationships: Option<Box<IssueRelationships>>,
    pub issue: IssueRef,
    /// The key as its tracker shows it: `#123`, `ENG-123`.
    pub display_key: String,
    pub title: String,
    pub state: IssueState,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<IssueUser>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<IssueLabel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<IssueUser>,
    #[serde(default)]
    pub comment_count: u64,
    pub created_at: SessionTimestamp,
    pub updated_at: SessionTimestamp,
    /// Whether the issue may be changed from this Server: its scope belongs
    /// to one of its Workspaces. An issue elsewhere is read with a Forge
    /// Host's credentials lent, and never written.
    #[serde(default)]
    pub writable: bool,
}

/// A pull request an issue names: one that closes it where merged, or one
/// that only mentions it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLinkedPullRequest {
    pub url: String,
    /// `owner/repo#123`, or `#123` within the issue's own scope.
    pub display_key: String,
    pub title: String,
    pub state: PullRequestState,
    /// Whether merging it closes the issue, rather than only mentioning it.
    pub closes_issue: bool,
}

/// What happened to an issue, beside its comments.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueEventKind {
    Closed,
    Reopened,
    Labeled,
    Unlabeled,
    Assigned,
    Unassigned,
    Renamed,
    /// It was mentioned from elsewhere: a commit, a pull request, another
    /// issue.
    Referenced,
    /// Its tracker moved it to another state of its workflow. GitHub keeps no
    /// such event: an issue's planning status changes without a trace in its
    /// timeline, which tells only of its opening and closing.
    StateChanged,
    /// A kind this build does not know, from a side newer than it, or one
    /// its tracker reported that Shaman does not show.
    #[serde(other)]
    Unknown,
}

/// One event of an issue's timeline.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueEvent {
    pub kind: IssueEventKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<IssueUser>,
    pub at: SessionTimestamp,
    /// The label added or taken away.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whom it was assigned to, or no longer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Its title before and after a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The state it moved to, and why it closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<IssueState>,
    /// What referenced it, where something did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_title: Option<String>,
}

/// A reaction, as GitHub's eight are named.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueReactionKind {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// How many reacted one way, and whether this viewer is among them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueReactionGroup {
    pub kind: IssueReactionKind,
    pub count: u64,
    #[serde(default)]
    pub viewer_reacted: bool,
}

/// Whom a comment is for, on a tracker that tells them apart: the team
/// alone, or the customer it answers too.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueCommentAudience {
    Internal,
    Public,
    /// An audience this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// One comment on an issue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueComment {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<IssueUser>,
    pub body: String,
    pub created_at: SessionTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<SessionTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Whether only the team sees it, on a tracker that tells audiences
    /// apart: the one thing a comment says of its audience, which
    /// [`Self::audience`] reads, so the two can never disagree.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internal: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<IssueReactionGroup>,
}

impl IssueComment {
    /// Whom the comment is for: the team alone where it is internal, and
    /// everyone who sees its issue otherwise.
    pub const fn audience(&self) -> IssueCommentAudience {
        if self.internal {
            IssueCommentAudience::Internal
        } else {
            IssueCommentAudience::Public
        }
    }
}

/// One issue whole: everything its reader shows, everything it may be
/// changed to, and what this viewer may do to it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueDetail {
    #[serde(flatten)]
    pub summary: IssueSummary,
    pub body: String,
    /// Every state it may be moved to, in its tracker's workflow order, its
    /// own among them.
    pub states: Vec<IssueStateOption>,
    pub capabilities: IssueCapabilities,
    pub viewer_permissions: IssueViewerPermissions,
    /// The audiences a comment on it may be written for: none where its
    /// tracker does not tell them apart, in which case every comment is
    /// for everyone who sees the issue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comment_audiences: Vec<IssueCommentAudience>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked_pull_requests: Vec<IssueLinkedPullRequest>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<IssueReactionGroup>,
    /// Its latest comments, oldest first.
    #[serde(default)]
    pub comments: Vec<IssueComment>,
    /// Where the comments before those begin, where there are any:
    /// `POST /v1/issues/comments/list` reads them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments_cursor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline: Vec<IssueEvent>,
    /// When it was last closed, where it is closed and its tracker says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<SessionTimestamp>,
    /// Relationship mutations that failed after the issue itself was filed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relationship_errors: Vec<IssueRelationshipError>,
}

/// A relationship mutation that failed after an issue was filed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueRelationshipError {
    pub kind: IssueErrorKind,
    pub message: String,
}

/// Why an Issue Tracker could not do what was asked of it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueErrorKind {
    /// Nothing reaches the tracker from this Server: no credential speaks
    /// for the user there, or it is no tracker this Server recognises.
    NotConfigured,
    /// The host is turned off in this Server's Settings.
    HostDisabled,
    /// The tracker refused the credential that spoke for the user.
    Unauthenticated,
    /// The credential is good, but may not do or see what was asked.
    Forbidden,
    /// The tracker's rate limit is spent: nothing is asked of it again until
    /// `retry_at`, where known.
    RateLimited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<SessionTimestamp>,
        #[serde(default)]
        secondary: bool,
    },
    /// The tracker has no such issue, or does not show it.
    NotFound,
    /// The tracker does not offer what was asked.
    UnsupportedFeature,
    /// The tracker did not answer, or answered with a failure of its own.
    UpstreamUnavailable,
    /// The issue's scope belongs to none of this Server's Workspaces: it is
    /// read with credentials lent, and never written.
    ReadOnly,
    /// What was asked cannot be done as asked: an empty title, a state the
    /// issue does not offer.
    InvalidInput,
    /// The state named fits more than one of the workflow's transitions:
    /// one of `candidates` must be named instead.
    AmbiguousTransition { candidates: Vec<String> },
    /// The tracker cannot write the body back as the text it was written
    /// in.
    UnsupportedRichTextEdit,
    /// The issue is closed, and its tracker ignores a new reason for closing
    /// it until it is reopened.
    ReopenRequired,
    /// The comment's audience is not one the issue offers.
    AudienceNotAllowed,
    /// The tracker answered as though it took the change, but dropped part
    /// of it: labels or assignees this viewer may not set.
    SilentWriteRejected,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl IssueErrorKind {
    /// What the kind means, in a few words a sentence can end with.
    pub fn words(&self) -> &'static str {
        match self {
            Self::NotConfigured => "no credential is configured for it",
            Self::HostDisabled => "it is turned off in this server's settings",
            Self::Unauthenticated => "it refused the credential",
            Self::Forbidden => "the credential may not do that there",
            Self::RateLimited { .. } => "its rate limit is spent for now",
            Self::NotFound => "it has no such issue, or does not show it",
            Self::UnsupportedFeature => "it does not offer that",
            Self::UpstreamUnavailable => "it did not answer",
            Self::ReadOnly => "the issue is outside this server's workspaces, so it is read-only",
            Self::InvalidInput => "what was asked cannot be done as asked",
            Self::AmbiguousTransition { .. } => "more than one transition fits that state",
            Self::UnsupportedRichTextEdit => "its body cannot be edited as written",
            Self::ReopenRequired => "it must be reopened before it is closed another way",
            Self::AudienceNotAllowed => "that audience is not offered for it",
            Self::SilentWriteRejected => "it dropped part of the change",
            Self::Unknown => "of a reason this build does not know",
        }
    }
}

/// An [`IssueErrorKind`] this reader reads: one it does not know reads as
/// [`IssueErrorKind::Unknown`], and one it cannot read at all as none, so the
/// error it stands in is still read (ADR-0078).
pub(crate) fn readable_issue_error<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<IssueErrorKind>>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|kind| serde_json::from_value(kind).ok())
        .map(Box::new))
}

/// What an Issue Scope is to one of a Server's Workspaces, where it belongs
/// to one.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueScopeEntry {
    pub scope: IssueScopeRef,
    /// The Workspace it belongs to.
    pub workspace_id: WorkspaceId,
    /// Whether it is the Workspace's primary Issue Scope: its `upstream`
    /// remote's, or its `origin`'s where it has no `upstream`.
    pub primary: bool,
    /// The remote it was derived from, where it was derived from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Whether the scope takes issues at all, where its tracker said: a
    /// fork usually does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issues_enabled: Option<bool>,
    /// Whether issues in it may be changed from this Server.
    pub writable: bool,
}

/// A URL shape a tracker this Server reaches recognises as an issue's, so a
/// Client knows what to send to `POST /v1/issues/resolve-url` without
/// parsing a tracker's URLs itself: `https://github.com/{scope}/issues/{key}`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueUrlPattern {
    pub tracker: IssueTrackerKind,
    pub host: String,
    pub pattern: String,
}

/// What `GET /v1/issues/scopes` answers.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueScopes {
    pub scopes: Vec<IssueScopeEntry>,
    #[serde(default)]
    pub url_patterns: Vec<IssueUrlPattern>,
}

/// Which of open and closed a listing reads.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueListState {
    #[default]
    Open,
    Closed,
    All,
    /// A choice this build does not know, from a side newer than it: a
    /// listing reads it as every issue, open or closed.
    #[serde(other)]
    Unknown,
}

/// Which issues a listing reads first.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueListSort {
    /// Those changed most lately.
    #[default]
    Updated,
    /// Those opened most lately.
    Created,
    /// An order this build does not know, from a side newer than it: a
    /// listing reads it as [`Self::Updated`].
    #[serde(other)]
    Unknown,
}

impl IssueListSort {
    /// Whether it is the order a listing takes where none is named, which is
    /// left unsaid on the wire.
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// What a listing reads: the filters a Saved View keeps, beside where it
/// reads them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueFilter {
    /// Words to find, searched as words: never read as the tracker's own
    /// query syntax.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default)]
    pub state: IssueListState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Issues assigned to this login, or to the viewer where it is `@me`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Issues opened by this login, or by the viewer where it is `@me`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Issues naming this login, or the viewer where it is `@me`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentions: Option<String>,
    /// Which issues are read first.
    #[serde(default, skip_serializing_if = "IssueListSort::is_default")]
    pub sort: IssueListSort,
}

/// What `POST /v1/issues/list` is asked.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueListRequest {
    /// The Workspaces whose Issue Scopes are listed; all of the Server's
    /// where none are named.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_ids: Vec<WorkspaceId>,
    /// Workspaces left out, as a Saved View hides them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hide_workspaces: Vec<WorkspaceId>,
    #[serde(default)]
    pub filter: IssueFilter,
    /// Where each part of the listing goes on from, by the opaque key the
    /// last page's `next_cursors` gave it: only those parts are read where
    /// any is given, and every part from its start where none is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cursors: BTreeMap<String, String>,
    /// How many issues each part reads at most.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_size: Option<u32>,
}

/// One tracker a listing read, and as whom.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueTrackerStanding {
    pub tracker: IssueTrackerKind,
    pub host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_login: Option<String>,
    pub capabilities: IssueCapabilities,
}

/// Part of a listing that could not be read now, and why: the rest of the
/// listing stands beside it, and so does what was last read of the part
/// itself, where that was lately enough to show.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueListError {
    pub tracker: IssueTrackerKind,
    pub host: String,
    /// The scopes the part read.
    pub scopes: Vec<String>,
    pub kind: IssueErrorKind,
    pub message: String,
}

/// What `POST /v1/issues/list` answers.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueListing {
    pub entries: Vec<IssueSummary>,
    /// Where each part with more to read goes on from.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub next_cursors: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trackers: Vec<IssueTrackerStanding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<IssueListError>,
    /// The cursors asked with that lead nowhere any more, the scopes listed
    /// having changed since they were given: they are never to be asked with
    /// again. What is left of those is listed from its start, so whoever asked
    /// may be told again of issues they know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settled_cursors: Vec<String>,
}

/// What `POST /v1/issues/resolve-url` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueUrlRequest {
    pub url: String,
}

/// What `POST /v1/issues/resolve-url` answers: the issue the URL names, and
/// whether it may be changed from this Server.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolvedIssueUrl {
    pub issue: IssueRef,
    pub display_key: String,
    pub writable: bool,
    /// The Workspaces whose scopes hold it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_ids: Vec<WorkspaceId>,
}

/// What `POST /v1/issues/detail` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueDetailRequest {
    /// Omit to skip relationships, send an empty map to start, then the
    /// returned cursors for any remaining pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationship_cursors: Option<BTreeMap<String, String>>,
    pub issue: IssueRef,
    /// Whether its timeline is read too.
    #[serde(default = "yes")]
    pub include_timeline: bool,
}

const fn yes() -> bool {
    true
}

/// What `POST /v1/issues/statuses` is asked.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueStatusesRequest {
    pub issues: Vec<IssueRef>,
}

/// How one issue stands now, or why that could not be read.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueStatus {
    pub issue: IssueRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<IssueState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<IssueErrorKind>,
}

/// What `POST /v1/issues/statuses` answers, in the order it was asked.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueStatuses {
    pub statuses: Vec<IssueStatus>,
}

/// What `POST /v1/issues/comments/list` is asked: the comments before
/// `cursor`, as an issue's detail or the last page gave it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueCommentsRequest {
    pub issue: IssueRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// A page of an issue's comments, oldest first, and where those before it
/// begin.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueCommentPage {
    pub comments: Vec<IssueComment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// What `POST /v1/issues/candidates` is asked: whom an issue in `scope` may
/// be assigned to and which labels it may carry, those matching `query`
/// where the tracker searches.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueCandidatesRequest {
    pub scope: IssueScopeRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// What `POST /v1/issues/candidates` answers.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueCandidates {
    pub assignees: Vec<IssueAssigneeCandidate>,
    pub labels: Vec<IssueLabel>,
    /// Whether `assignees` is what the tracker found for the query rather
    /// than everyone it lists.
    #[serde(default)]
    pub assignee_search: bool,
}

/// What `POST /v1/issues/templates` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueTemplatesRequest {
    pub scope: IssueScopeRef,
}

/// A template a new issue may begin from, its form flattened to the
/// Markdown draft it fills in.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueTemplate {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
}

/// Somewhere a scope sends people instead of filing an issue: a support
/// forum, a security policy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueExternalTemplate {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
}

/// What `POST /v1/issues/templates` answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueTemplates {
    pub templates: Vec<IssueTemplate>,
    /// Whether an issue may be filed from no template at all.
    pub blank_issues_enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_templates: Vec<IssueExternalTemplate>,
    /// Whether the scope takes issues at all.
    pub issues_enabled: bool,
}

/// Where a Child Issue is placed among its parent's children.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueChildOrder {
    /// Directly before this sibling Child Issue under the same parent.
    Before { sibling: IssueRef },
    /// Directly after this sibling Child Issue under the same parent.
    After { sibling: IssueRef },
    /// First among its parent's children.
    First,
    /// Last among its parent's children.
    Last,
    /// An ordering kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Relationships to attach when filing a new issue.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CreateIssueRelationships {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<IssueRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_order: Option<IssueChildOrder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<IssueRef>,
}

impl CreateIssueRelationships {
    /// Whether no relationship edit is requested.
    pub fn is_empty(&self) -> bool {
        self.parent.is_none() && self.child_order.is_none() && self.blocked_by.is_empty()
    }
}

/// How an issue's parent relationship is changed.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueParentChange {
    /// Place the issue under `parent`; refuses if it already has another
    /// parent unless `replace_parent` is true.
    Set {
        parent: IssueRef,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replace_parent: bool,
    },
    /// Remove the issue from its current parent, if any.
    Clear,
    /// A change this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

/// Relationship changes to apply to an existing issue.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateIssueRelationships {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<IssueParentChange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_order: Option<IssueChildOrder>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_blocked_by: Vec<IssueRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_blocked_by: Vec<IssueRef>,
}

impl UpdateIssueRelationships {
    /// Whether no relationship edit is requested.
    pub fn is_empty(&self) -> bool {
        self.parent.is_none()
            && self.child_order.is_none()
            && self.add_blocked_by.is_empty()
            && self.remove_blocked_by.is_empty()
    }
}

/// What `POST /v1/issues/create` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CreateIssueRequest {
    pub scope: IssueScopeRef,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Assignees, by login.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    /// The top-level Session the new issue is linked to, as created from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    /// Optional parent, child placement, and blockers to attach when filed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationships: Option<CreateIssueRelationships>,
}

/// What `POST /v1/issues/update` is asked: each field given replaces what
/// the issue holds, and each left out stands.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UpdateIssueRequest {
    pub issue: IssueRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    /// Assignees, by login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
    /// Optional parent, child placement, and blocker mutations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relationships: Option<UpdateIssueRelationships>,
}

/// What `POST /v1/issues/state` is asked: the name of one of the states the
/// issue's detail offers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SetIssueStateRequest {
    pub issue: IssueRef,
    pub state: String,
}

/// What `POST /v1/issues/comments` is asked. Where the issue tells
/// audiences apart and none is named, the comment is internal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct CommentOnIssueRequest {
    pub issue: IssueRef,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<IssueCommentAudience>,
}

/// What `POST /v1/issues/reactions` is asked: a reaction added to, or taken
/// from, the issue or one of its comments.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueReactionRequest {
    pub issue: IssueRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
    pub reaction: IssueReactionKind,
    /// Whether it is added, rather than taken away.
    pub add: bool,
}

/// What `POST /v1/issues/reactions` answers: how the issue or comment's
/// reactions stand after.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueReactions {
    pub reactions: Vec<IssueReactionGroup>,
}

/// How an Issue Link came to be.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(rename_all = "snake_case")]
pub enum IssueLinkSource {
    /// A user prompt named it (ADR-0127).
    Referenced,
    /// The user linked it.
    Manual,
    /// The Session was started from the issue, or the issue filed from the
    /// Session.
    Created,
    /// An Agent linked it, through the Broker.
    Agent,
    /// A source this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl IssueLinkSource {
    /// The source, as the Session database spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Referenced => "referenced",
            Self::Manual => "manual",
            Self::Created => "created",
            Self::Agent => "agent",
            Self::Unknown => "unknown",
        }
    }

    /// The source `name` spells.
    pub fn parse(name: &str) -> Self {
        match name {
            "referenced" => Self::Referenced,
            "manual" => Self::Manual,
            "created" => Self::Created,
            "agent" => Self::Agent,
            _ => Self::Unknown,
        }
    }
}

/// An Issue Link: an issue a top-level Session is about, kept with the
/// Session however it Moves, beside what was known of the issue when it was
/// linked. How the issue stands now is read on demand
/// (`POST /v1/issues/statuses`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionIssueLink {
    pub issue: IssueRef,
    pub display_key: String,
    pub title: String,
    pub url: String,
    pub source: IssueLinkSource,
    pub linked_at: SessionTimestamp,
}

/// An issue a request links a Session to, beside what its asker knows of it.
/// The Server reads the issue itself, and what its tracker says stands over
/// what the asker did. What the asker said stands only where a Session is
/// begun from an issue whose tracker does not answer, since that never keeps
/// the Session from beginning; any other link to such an issue is refused.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLinkRequest {
    pub issue: IssueRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// What `POST /v1/sessions/{session_id}/issues` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LinkSessionIssueRequest {
    #[serde(flatten)]
    pub link: IssueLinkRequest,
    /// How the link came to be: the user's own where left out.
    #[serde(default = "manual")]
    pub source: IssueLinkSource,
}

const fn manual() -> IssueLinkSource {
    IssueLinkSource::Manual
}

/// What `DELETE /v1/sessions/{session_id}/issues` is asked.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct UnlinkSessionIssueRequest {
    pub issue: IssueRef,
}

/// What a Session's Issue Link routes answer: every link it holds after.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionIssueLinks {
    pub session_id: SessionId,
    pub links: Vec<SessionIssueLink>,
}

/// What `POST /v1/issues/linked-sessions` is asked.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLinkedSessionsRequest {
    pub issues: Vec<IssueRef>,
}

/// A Session linking an issue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLinkedSession {
    pub session_id: SessionId,
    pub title: String,
    pub source: IssueLinkSource,
    pub linked_at: SessionTimestamp,
}

/// The Sessions linking one issue.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLinkedSessionsEntry {
    pub issue: IssueRef,
    pub sessions: Vec<IssueLinkedSession>,
}

/// What `POST /v1/issues/linked-sessions` answers, in the order it was
/// asked.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueLinkedSessions {
    pub entries: Vec<IssueLinkedSessionsEntry>,
}

/// A Workspace a Saved View leaves out, by the Server it lives on — none for
/// the Server keeping the view — and its identity there.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct HiddenWorkspace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub workspace_id: WorkspaceId,
}

/// What a Saved View is made or replaced from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueSavedViewInput {
    pub name: String,
    #[serde(default)]
    pub filter: IssueFilter,
    /// The Workspaces it leaves out, so one added later shows in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hide_workspaces: Vec<HiddenWorkspace>,
}

/// A Saved View: a named filter its user keeps on the Server, read by every
/// Client and Peer of it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueSavedView {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub filter: IssueFilter,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hide_workspaces: Vec<HiddenWorkspace>,
    pub created_at: SessionTimestamp,
    pub updated_at: SessionTimestamp,
}

/// What `GET /v1/issues/saved-views` answers, in the order they were made.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct IssueSavedViews {
    pub views: Vec<IssueSavedView>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_a_newer_side_sends_read_as_unknown() {
        assert_eq!(
            serde_json::from_str::<IssueTrackerKind>("\"jira\"").unwrap(),
            IssueTrackerKind::Unknown
        );
        assert_eq!(
            serde_json::from_value::<IssueErrorKind>(serde_json::json!({ "kind": "invented" }))
                .unwrap(),
            IssueErrorKind::Unknown
        );
        assert_eq!(
            serde_json::from_str::<IssueLinkSource>("\"imported\"").unwrap(),
            IssueLinkSource::Unknown
        );
        assert_eq!(
            serde_json::from_value::<IssueChildOrder>(serde_json::json!({ "kind": "middle" }))
                .unwrap(),
            IssueChildOrder::Unknown
        );
        assert_eq!(
            serde_json::from_value::<IssueParentChange>(serde_json::json!({ "kind": "swap" }))
                .unwrap(),
            IssueParentChange::Unknown
        );
    }

    #[test]
    fn references_to_one_issue_are_equal_however_they_are_cased() {
        let one = IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: "GitHub.com".into(),
            site: String::new(),
            scope: "Acme/Widgets".into(),
            key: " 12 ".into(),
            connection_id: None,
        };
        let other = IssueRef {
            host: "github.com".into(),
            scope: "acme/widgets".into(),
            key: "12".into(),
            ..one.clone()
        };
        assert!(one.same_issue(&other));
        assert_eq!(one.normalized(), other.normalized());
        for spelled in ["#12", "012", "+12", " #0012 "] {
            let spelled = IssueRef {
                key: spelled.into(),
                ..one.clone()
            };
            assert_eq!(spelled.normalized(), other, "{spelled:?}");
        }
        // What is no number is no GitHub issue's, and is left to be refused.
        for (spelled, kept) in [
            ("twelve", "twelve"),
            ("#", "#"),
            ("-12", "-12"),
            ("000", "0"),
        ] {
            let spelled = IssueRef {
                key: spelled.into(),
                ..one.clone()
            };
            assert_eq!(spelled.normalized().key, kept);
        }
    }

    #[test]
    fn a_comments_audience_is_what_its_one_mark_says() {
        let comment = |internal| IssueComment {
            id: "1".into(),
            author: None,
            body: "Words".into(),
            created_at: SessionTimestamp(1),
            updated_at: None,
            url: None,
            internal,
            reactions: Vec::new(),
        };
        assert_eq!(comment(true).audience(), IssueCommentAudience::Internal);
        assert_eq!(comment(false).audience(), IssueCommentAudience::Public);
    }
}
