//! The Issue Trackers a Server reaches (ADR-0110): GitHub Issues first,
//! through its Forge Hosts, behind a trait any tracker implements.
//!
//! [`IssueTrackers`] is what the rest of the Server asks. It derives each
//! Workspace's Issue Scopes from its Repository, through whichever tracker
//! recognises them; decides whether an issue may be changed from here — only
//! where its scope belongs to one of this Server's Workspaces, every other
//! issue being read with a Forge Host's credentials lent and refused every
//! write as [`IssueErrorKind::ReadOnly`]; and holds the rules no tracker may
//! bend, such as a comment on an issue whose tracker tells audiences apart
//! being internal unless said otherwise. Each tracker is an
//! [`IssueTrackerService`]: GitHub's derives its scopes from Forge remotes
//! ([`github`]), and a standalone tracker added later binds its own.
//!
//! Nothing read of a tracker is kept anywhere but in memory.

use std::{collections::BTreeMap, fmt, path::PathBuf, sync::Arc, time::Duration};

use async_trait::async_trait;

use crate::{
    clock::ServerClock,
    forge::{Cached, ForgeError, Priority, ReadCache},
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, ForgeErrorKind, IssueCandidates, IssueComment,
        IssueCommentAudience, IssueCommentPage, IssueDetail, IssueErrorKind, IssueFilter,
        IssueLinkRequest, IssueLinkSource, IssueListError, IssueListRequest, IssueListing,
        IssueReactionRequest, IssueReactions, IssueRef, IssueScopeEntry, IssueScopeRef,
        IssueScopes, IssueStatus, IssueTemplates, IssueTrackerKind, IssueUrlPattern,
        IssueViewerPermissions, ResolvedIssueUrl, SessionIssueLink, SessionTimestamp,
        SetIssueStateRequest, UpdateIssueRequest, WorkspaceId,
    },
};

pub mod github;
pub(crate) mod preamble;
pub mod remotes;

/// How many issues a part of a listing reads where its asker does not say.
pub const DEFAULT_PAGE_SIZE: u32 = 30;
/// The most issues a part of a listing reads, however many are asked for.
pub const MAX_PAGE_SIZE: u32 = 100;
/// How long the Issue Scopes the Workspaces derive are kept before they are
/// derived again.
const SCOPES_TTL: Duration = Duration::from_secs(30);
/// How many sets of Workspaces' scopes are kept: those standing now, and the
/// last few before a Workspace came or went.
const SCOPE_SETS_KEPT: usize = 4;

/// Why an Issue Tracker could not do what was asked of it: its kind, and a
/// sentence a person can read, which names no token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueError {
    pub kind: IssueErrorKind,
    pub message: String,
}

impl IssueError {
    pub fn new(kind: IssueErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The refusal of a write to `issue`, outside this Server's Workspaces.
    pub fn read_only(scope: &str) -> Self {
        Self::new(
            IssueErrorKind::ReadOnly,
            format!(
                "{scope} belongs to none of this server's workspaces, so its issues are read-only here"
            ),
        )
    }
}

impl fmt::Display for IssueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for IssueError {}

impl From<ForgeError> for IssueError {
    fn from(error: ForgeError) -> Self {
        let kind = match error.kind {
            ForgeErrorKind::NotConfigured => IssueErrorKind::NotConfigured,
            ForgeErrorKind::HostDisabled => IssueErrorKind::HostDisabled,
            ForgeErrorKind::Unauthenticated => IssueErrorKind::Unauthenticated,
            ForgeErrorKind::Forbidden => IssueErrorKind::Forbidden,
            ForgeErrorKind::RateLimited {
                retry_at,
                secondary,
            } => IssueErrorKind::RateLimited {
                retry_at,
                secondary,
            },
            ForgeErrorKind::NotFound => IssueErrorKind::NotFound,
            ForgeErrorKind::UnsupportedHostFeature => IssueErrorKind::UnsupportedFeature,
            ForgeErrorKind::UpstreamUnavailable => IssueErrorKind::UpstreamUnavailable,
            ForgeErrorKind::Unknown => IssueErrorKind::Unknown,
        };
        Self::new(kind, error.message)
    }
}

/// One Workspace's Repository, as Issue Scopes are derived from it: where
/// its Git metadata — its `config` among it — lies.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceRepository {
    pub workspace_id: WorkspaceId,
    pub metadata_directory: PathBuf,
}

/// How a listing's scopes are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListGrouping {
    /// Each scope apart, so each answers for itself: one Workspace's.
    PerScope,
    /// As few reads as the tracker can answer many scopes with at once,
    /// each part failing alone: many Workspaces'.
    Batched,
}

/// What one listing asks of a tracker.
#[derive(Clone, Debug)]
pub struct ListQuery<'a> {
    /// The scopes listed, each the tracker's own, already deduplicated.
    pub scopes: &'a [IssueScopeRef],
    pub filter: &'a IssueFilter,
    /// Where each part goes on from; every part from its start where empty.
    pub cursors: &'a BTreeMap<String, String>,
    pub page_size: u32,
    pub grouping: ListGrouping,
}

/// An Issue Tracker, as [`IssueTrackers`] asks it: reached however it is
/// reached — GitHub's through a Forge Host — and asked in its own terms.
/// It never decides whether an issue may be written: [`IssueTrackers`]
/// refuses a write outside this Server's Workspaces before it is asked.
#[async_trait]
pub trait IssueTrackerService: Send + Sync {
    /// Which tracker this is.
    fn kind(&self) -> IssueTrackerKind;

    /// The URL shapes of an issue on each host the tracker reaches.
    async fn url_patterns(&self) -> Vec<IssueUrlPattern>;

    /// The issue `url` names, and its display key, where it names one on a
    /// host this tracker reaches.
    async fn resolve_url(&self, url: &str) -> Option<(IssueRef, String)>;

    /// The Issue Scopes each of `repositories` derives, primary first.
    async fn scopes(
        &self,
        repositories: &[WorkspaceRepository],
        priority: Priority,
    ) -> Vec<IssueScopeEntry>;

    /// A page of issues across `query.scopes`, every part that could not be
    /// read named among its errors and the rest standing.
    async fn list(&self, query: ListQuery<'_>, priority: Priority) -> IssueListing;

    /// `issue` whole: everything a reader shows, its labels, assignees and
    /// linked pull requests read to the end.
    async fn detail(
        &self,
        issue: &IssueRef,
        include_timeline: bool,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError>;

    /// How each of `issues` stands now, in the order asked.
    async fn statuses(&self, issues: &[IssueRef], priority: Priority) -> Vec<IssueStatus>;

    /// The comments of `issue` before `cursor`, or its latest.
    async fn comments(
        &self,
        issue: &IssueRef,
        cursor: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCommentPage, IssueError>;

    /// Whom an issue in `scope` may be assigned to, and the labels it may
    /// carry.
    async fn candidates(
        &self,
        scope: &IssueScopeRef,
        query: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCandidates, IssueError>;

    /// The templates `scope` offers new issues.
    async fn templates(
        &self,
        scope: &IssueScopeRef,
        priority: Priority,
    ) -> Result<IssueTemplates, IssueError>;

    async fn create(
        &self,
        request: &CreateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError>;

    async fn update(
        &self,
        request: &UpdateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError>;

    async fn set_state(
        &self,
        request: &SetIssueStateRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError>;

    async fn comment(
        &self,
        request: &CommentOnIssueRequest,
        priority: Priority,
    ) -> Result<IssueComment, IssueError>;

    async fn react(
        &self,
        request: &IssueReactionRequest,
        priority: Priority,
    ) -> Result<IssueReactions, IssueError>;
}

/// Where the Workspaces' Repositories are read from, as each derivation of
/// their scopes needs them.
type Repositories = dyn Fn() -> Vec<WorkspaceRepository> + Send + Sync;

/// A Server's Issue Trackers.
#[derive(Clone)]
pub struct IssueTrackers {
    inner: Arc<Inner>,
}

struct Inner {
    trackers: Vec<Arc<dyn IssueTrackerService>>,
    repositories: Box<Repositories>,
    /// By the Repositories they were derived from, so a Workspace added is
    /// never judged by what was derived without it.
    scopes: ReadCache<Vec<WorkspaceRepository>, Vec<IssueScopeEntry>>,
}

impl fmt::Debug for IssueTrackers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssueTrackers")
            .finish_non_exhaustive()
    }
}

impl IssueTrackers {
    /// The trackers `trackers`, deriving scopes from the Repositories
    /// `repositories` reads each time they are derived.
    pub fn new(
        trackers: Vec<Arc<dyn IssueTrackerService>>,
        clock: ServerClock,
        repositories: impl Fn() -> Vec<WorkspaceRepository> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                trackers,
                repositories: Box::new(repositories),
                scopes: ReadCache::new(clock, SCOPE_SETS_KEPT, SCOPES_TTL),
            }),
        }
    }

    fn tracker(&self, kind: IssueTrackerKind) -> Result<&Arc<dyn IssueTrackerService>, IssueError> {
        self.inner
            .trackers
            .iter()
            .find(|tracker| tracker.kind() == kind)
            .ok_or_else(|| {
                IssueError::new(
                    IssueErrorKind::NotConfigured,
                    format!(
                        "this server reaches no {} issue tracker",
                        match kind {
                            IssueTrackerKind::GitHub => "GitHub",
                            IssueTrackerKind::Unknown => "such",
                        }
                    ),
                )
            })
    }

    /// Every Issue Scope the Workspaces derive, as last derived within a
    /// short while.
    async fn derived_scopes(&self, priority: Priority) -> Vec<IssueScopeEntry> {
        let tracker = self.clone();
        let mut repositories = (self.inner.repositories)();
        repositories.sort_by(|left, right| left.workspace_id.cmp(&right.workspace_id));
        self.inner
            .scopes
            .get(
                repositories.clone(),
                |_| SCOPES_TTL,
                move || async move {
                    let mut scopes = Vec::new();
                    for service in &tracker.inner.trackers {
                        scopes.extend(service.scopes(&repositories, priority).await);
                    }
                    Ok(scopes)
                },
            )
            .await
            .map(Cached::into_value)
            .unwrap_or_default()
    }

    /// What `GET /v1/issues/scopes` answers.
    pub async fn scopes(&self) -> IssueScopes {
        let scopes = self.derived_scopes(Priority::Interactive).await;
        let mut url_patterns = Vec::new();
        for tracker in &self.inner.trackers {
            url_patterns.extend(tracker.url_patterns().await);
        }
        IssueScopes {
            scopes,
            url_patterns,
        }
    }

    /// The Workspaces whose scopes hold `scope`.
    async fn owners(&self, scope: &IssueScopeRef, priority: Priority) -> Vec<WorkspaceId> {
        let wanted = scope.normalized();
        let mut owners = self
            .derived_scopes(priority)
            .await
            .into_iter()
            .filter(|entry| same_scope(&entry.scope.normalized(), &wanted))
            .map(|entry| entry.workspace_id)
            .collect::<Vec<_>>();
        owners.dedup();
        owners
    }

    /// Whether issues in `scope` may be changed from this Server: it belongs
    /// to one of its Workspaces.
    pub async fn writable(&self, scope: &IssueScopeRef, priority: Priority) -> bool {
        !self.owners(scope, priority).await.is_empty()
    }

    /// Refuses a write to `scope` where it is not writable from here.
    async fn writable_or_refused(
        &self,
        scope: &IssueScopeRef,
        priority: Priority,
    ) -> Result<(), IssueError> {
        if self.writable(scope, priority).await {
            Ok(())
        } else {
            Err(IssueError::read_only(&scope.scope))
        }
    }

    /// What `POST /v1/issues/list` answers: the Issue Scopes of the
    /// Workspaces asked for — every Workspace's where none is — but those
    /// hidden, each tracker's read together, one Workspace's scope by scope
    /// and many Workspaces' in as few reads as their trackers allow.
    pub async fn list(&self, request: &IssueListRequest, priority: Priority) -> IssueListing {
        let derived = self.derived_scopes(priority).await;
        let chosen = derived
            .iter()
            .filter(|entry| {
                request.workspace_ids.is_empty()
                    || request.workspace_ids.contains(&entry.workspace_id)
            })
            .filter(|entry| !request.hide_workspaces.contains(&entry.workspace_id))
            .collect::<Vec<_>>();
        let mut workspaces = chosen
            .iter()
            .map(|entry| &entry.workspace_id)
            .collect::<Vec<_>>();
        workspaces.sort();
        workspaces.dedup();
        let grouping = if workspaces.len() <= 1 {
            ListGrouping::PerScope
        } else {
            ListGrouping::Batched
        };
        let page_size = request
            .page_size
            .unwrap_or(DEFAULT_PAGE_SIZE)
            .clamp(1, MAX_PAGE_SIZE);
        let mut listing = IssueListing::default();
        for tracker in &self.inner.trackers {
            let mut scopes = chosen
                .iter()
                .filter(|entry| entry.scope.tracker == tracker.kind())
                // A scope that takes no issues has none to list.
                .filter(|entry| entry.issues_enabled != Some(false))
                .map(|entry| entry.scope.normalized())
                .collect::<Vec<_>>();
            scopes.sort();
            scopes.dedup();
            if scopes.is_empty() {
                continue;
            }
            let mut part = tracker
                .list(
                    ListQuery {
                        scopes: &scopes,
                        filter: &request.filter,
                        cursors: &request.cursors,
                        page_size,
                        grouping,
                    },
                    priority,
                )
                .await;
            for entry in &mut part.entries {
                entry.writable = true;
            }
            listing.entries.append(&mut part.entries);
            listing.next_cursors.append(&mut part.next_cursors);
            listing.trackers.append(&mut part.trackers);
            listing.errors.append(&mut part.errors);
        }
        listing
    }

    /// What `POST /v1/issues/resolve-url` answers.
    pub async fn resolve_url(&self, url: &str) -> Result<ResolvedIssueUrl, IssueError> {
        let mut resolved = None;
        for tracker in &self.inner.trackers {
            resolved = tracker.resolve_url(url).await;
            if resolved.is_some() {
                break;
            }
        }
        let (issue, display_key) = resolved.ok_or_else(|| {
            IssueError::new(
                IssueErrorKind::InvalidInput,
                "that URL names no issue on any tracker this server reaches",
            )
        })?;
        let workspace_ids = self.owners(&issue.scope_ref(), Priority::Interactive).await;
        Ok(ResolvedIssueUrl {
            writable: !workspace_ids.is_empty(),
            issue,
            display_key,
            workspace_ids,
        })
    }

    /// `issue` whole, as this Server may treat it: where it is read-only
    /// here, it says so, and offers its reader nothing to change.
    pub async fn detail(
        &self,
        issue: &IssueRef,
        include_timeline: bool,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let mut detail = self
            .tracker(issue.tracker)?
            .detail(issue, include_timeline, priority)
            .await?;
        self.stand(&mut detail, priority).await;
        Ok(detail)
    }

    /// Marks `detail` writable or not, taking away every permission where
    /// it is not.
    async fn stand(&self, detail: &mut IssueDetail, priority: Priority) {
        let writable = self
            .writable(&detail.summary.issue.scope_ref(), priority)
            .await;
        detail.summary.writable = writable;
        if !writable {
            detail.viewer_permissions = IssueViewerPermissions::default();
        }
    }

    /// What `POST /v1/issues/statuses` answers.
    pub async fn statuses(&self, issues: &[IssueRef], priority: Priority) -> Vec<IssueStatus> {
        let mut answered = vec![None; issues.len()];
        for tracker in &self.inner.trackers {
            let (positions, theirs): (Vec<_>, Vec<_>) = issues
                .iter()
                .enumerate()
                .filter(|(_, issue)| issue.tracker == tracker.kind())
                .map(|(position, issue)| (position, issue.clone()))
                .unzip();
            if theirs.is_empty() {
                continue;
            }
            for (position, status) in positions
                .into_iter()
                .zip(tracker.statuses(&theirs, priority).await)
            {
                answered[position] = Some(status);
            }
        }
        answered
            .into_iter()
            .zip(issues)
            .map(|(status, issue)| {
                status.unwrap_or_else(|| IssueStatus {
                    issue: issue.clone(),
                    title: None,
                    state: None,
                    error: Some(IssueErrorKind::NotConfigured),
                })
            })
            .collect()
    }

    pub async fn comments(
        &self,
        issue: &IssueRef,
        cursor: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCommentPage, IssueError> {
        self.tracker(issue.tracker)?
            .comments(issue, cursor, priority)
            .await
    }

    pub async fn candidates(
        &self,
        scope: &IssueScopeRef,
        query: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCandidates, IssueError> {
        self.tracker(scope.tracker)?
            .candidates(scope, query, priority)
            .await
    }

    pub async fn templates(
        &self,
        scope: &IssueScopeRef,
        priority: Priority,
    ) -> Result<IssueTemplates, IssueError> {
        self.tracker(scope.tracker)?
            .templates(scope, priority)
            .await
    }

    /// Files a new issue in a scope of this Server's Workspaces.
    pub async fn create(
        &self,
        request: &CreateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        if request.title.trim().is_empty() {
            return Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "an issue needs a title",
            ));
        }
        self.writable_or_refused(&request.scope, priority).await?;
        let mut detail = self
            .tracker(request.scope.tracker)?
            .create(request, priority)
            .await?;
        self.stand(&mut detail, priority).await;
        Ok(detail)
    }

    pub async fn update(
        &self,
        request: &UpdateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        if request
            .title
            .as_deref()
            .is_some_and(|title| title.trim().is_empty())
        {
            return Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "an issue needs a title",
            ));
        }
        self.writable_or_refused(&request.issue.scope_ref(), priority)
            .await?;
        let mut detail = self
            .tracker(request.issue.tracker)?
            .update(request, priority)
            .await?;
        self.stand(&mut detail, priority).await;
        Ok(detail)
    }

    pub async fn set_state(
        &self,
        request: &SetIssueStateRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        self.writable_or_refused(&request.issue.scope_ref(), priority)
            .await?;
        let mut detail = self
            .tracker(request.issue.tracker)?
            .set_state(request, priority)
            .await?;
        self.stand(&mut detail, priority).await;
        Ok(detail)
    }

    /// Comments on an issue: internally, where its tracker tells audiences
    /// apart and none is named, so a reply never reaches a customer by
    /// accident; and refused an audience the issue does not offer.
    pub async fn comment(
        &self,
        request: &CommentOnIssueRequest,
        priority: Priority,
    ) -> Result<IssueComment, IssueError> {
        if request.body.trim().is_empty() {
            return Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                "a comment needs words",
            ));
        }
        self.writable_or_refused(&request.issue.scope_ref(), priority)
            .await?;
        let tracker = self.tracker(request.issue.tracker)?;
        let detail = tracker.detail(&request.issue, false, priority).await?;
        let audience = comment_audience(&detail.comment_audiences, request.audience)?;
        let request = CommentOnIssueRequest {
            audience,
            ..request.clone()
        };
        tracker.comment(&request, priority).await
    }

    pub async fn react(
        &self,
        request: &IssueReactionRequest,
        priority: Priority,
    ) -> Result<IssueReactions, IssueError> {
        self.writable_or_refused(&request.issue.scope_ref(), priority)
            .await?;
        self.tracker(request.issue.tracker)?
            .react(request, priority)
            .await
    }

    /// The link `request` asks for, as a Session holds it: what its asker
    /// said of the issue, and whatever they left out read from its tracker,
    /// which must answer for it, so no link stands to an issue nobody read.
    pub async fn read_link(
        &self,
        request: &IssueLinkRequest,
        source: IssueLinkSource,
        linked_at: SessionTimestamp,
        priority: Priority,
    ) -> Result<SessionIssueLink, IssueError> {
        check_named(&request.issue)?;
        let said =
            request.display_key.is_some() && request.title.is_some() && request.url.is_some();
        let detail = if said {
            None
        } else {
            Some(self.detail(&request.issue, false, priority).await?)
        };
        Ok(issue_link(request, detail.as_ref(), source, linked_at))
    }

    /// The list error for `scopes` of `tracker` on `host` failing as `error`.
    pub fn list_error(
        tracker: IssueTrackerKind,
        host: &str,
        scopes: &[IssueScopeRef],
        error: &IssueError,
    ) -> IssueListError {
        IssueListError {
            tracker,
            host: host.to_owned(),
            scopes: scopes.iter().map(|scope| scope.scope.clone()).collect(),
            kind: error.kind.clone(),
            message: error.message.clone(),
        }
    }
}

/// Whether two normalized scopes are the same Issue Scope.
fn same_scope(left: &IssueScopeRef, right: &IssueScopeRef) -> bool {
    left.tracker == right.tracker
        && left.host == right.host
        && left.site == right.site
        && left.scope == right.scope
}

/// Refuses a reference naming no issue: one on a tracker this Server does
/// not know, which a newer side sent, or with a part missing.
pub(crate) fn check_named(issue: &IssueRef) -> Result<(), IssueError> {
    if issue.tracker == IssueTrackerKind::Unknown {
        return Err(IssueError::new(
            IssueErrorKind::NotConfigured,
            "this server knows no such issue tracker",
        ));
    }
    let issue = issue.normalized();
    if issue.host.is_empty() || issue.scope.is_empty() || issue.key.is_empty() {
        return Err(IssueError::new(
            IssueErrorKind::InvalidInput,
            "an issue is named by its host, its scope and its key",
        ));
    }
    Ok(())
}

/// The link `request` asks for, as a Session holds it: what its asker said of
/// the issue, then what `detail` says where it was read, then what its own
/// coordinates tell.
pub(crate) fn issue_link(
    request: &IssueLinkRequest,
    detail: Option<&IssueDetail>,
    source: IssueLinkSource,
    linked_at: SessionTimestamp,
) -> SessionIssueLink {
    let issue = request.issue.normalized();
    let summary = detail.map(|detail| &detail.summary);
    let said = |said: &Option<String>, read: Option<&String>| {
        said.as_ref()
            .or(read)
            .filter(|text| !text.trim().is_empty())
            .cloned()
    };
    SessionIssueLink {
        display_key: said(
            &request.display_key,
            summary.map(|summary| &summary.display_key),
        )
        .unwrap_or_else(|| default_display_key(&issue)),
        title: said(&request.title, summary.map(|summary| &summary.title)).unwrap_or_default(),
        // A link is opened by whoever reads it, so it leads to a web page or
        // where the issue's own coordinates say.
        url: said(&request.url, summary.map(|summary| &summary.url))
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
            .unwrap_or_else(|| default_url(&issue)),
        issue,
        source,
        linked_at,
    }
}

/// Where an issue is read on the web, as its coordinates alone say; empty
/// where they do not.
fn default_url(issue: &IssueRef) -> String {
    match issue.tracker {
        IssueTrackerKind::GitHub => {
            format!(
                "https://{}/{}/issues/{}",
                issue.host, issue.scope, issue.key
            )
        }
        IssueTrackerKind::Unknown => String::new(),
    }
}

/// How an issue's key is shown where nothing better is known: `#123` for a
/// GitHub issue, the key itself elsewhere.
fn default_display_key(issue: &IssueRef) -> String {
    match issue.tracker {
        IssueTrackerKind::GitHub => format!("#{}", issue.key),
        IssueTrackerKind::Unknown => issue.key.clone(),
    }
}

/// The audience a comment is written for, given the audiences its issue
/// offers and the one asked for: internal where audiences are told apart
/// and none was named, and refused one not offered.
fn comment_audience(
    offered: &[IssueCommentAudience],
    asked: Option<IssueCommentAudience>,
) -> Result<Option<IssueCommentAudience>, IssueError> {
    match asked {
        None if offered.is_empty() => Ok(None),
        None => Ok(Some(IssueCommentAudience::Internal)),
        // Where audiences are not told apart, every comment is public.
        Some(IssueCommentAudience::Public) if offered.is_empty() => Ok(None),
        Some(audience) if offered.contains(&audience) => Ok(Some(audience)),
        Some(_) => Err(IssueError::new(
            IssueErrorKind::AudienceNotAllowed,
            "that audience is not one this issue's comments may be written for",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_is_internal_unless_said_otherwise_where_audiences_are_told_apart() {
        use IssueCommentAudience::{Internal, Public};
        let offered = [Internal, Public];
        assert_eq!(comment_audience(&offered, None).unwrap(), Some(Internal));
        assert_eq!(
            comment_audience(&offered, Some(Public)).unwrap(),
            Some(Public)
        );
        assert_eq!(comment_audience(&[], None).unwrap(), None);
        assert_eq!(comment_audience(&[], Some(Public)).unwrap(), None);
        assert_eq!(
            comment_audience(&[], Some(Internal)).unwrap_err().kind,
            IssueErrorKind::AudienceNotAllowed
        );
        assert_eq!(
            comment_audience(&[Public], Some(Internal))
                .unwrap_err()
                .kind,
            IssueErrorKind::AudienceNotAllowed
        );
    }
}
