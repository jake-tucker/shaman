//! GitHub Issues, reached through the Server's Forge Hosts (ADR-0110).
//!
//! An Issue Scope is a repository, `owner/name`, on a Forge Host, derived
//! from a Workspace's `upstream` and `origin` remotes ([`scopes`]); an
//! issue's key is its number, shown as `#123`. Every read and write goes
//! through the [`Forge`] — its credentials, rate limits and batching — and
//! what is read is kept in memory alone, for as long as [`crate::forge::cache`]
//! says each kind of read stays fresh, every write of an issue forgetting
//! what was kept of it.
//!
//! Reads are GraphQL: listings as `search(type: ISSUE)` ([`search`]), an
//! issue whole with its labels, assignees and closing pull requests read to
//! the end ([`detail`]), and many issues' standing batched as aliased nodes.
//! Writes are REST where GitHub writes issues by REST, each guarded against
//! what GitHub answers as success yet does not do ([`writes`]): a pull
//! request written as an issue, labels or assignees dropped for want of
//! permission, a closed issue's reason left as it was, and an issue that has
//! moved to another repository than the one found writable. Planning statuses are
//! asked apart, on `github.com` alone, and not asked again for a while where
//! it refuses them ([`planning`]).

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use reqwest::Method;
use serde_json::{Value, json};

use super::{IssueError, IssueTrackerService, ListQuery, WorkspaceRepository};
use crate::{
    clock::ServerClock,
    forge::{
        ApiRequest, BatchPolicy, Forge, ForgeCredential, ForgeError, ForgeHost, Priority,
        ReadCache, cache::ttl, hygiene,
    },
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, ForgeErrorKind, IssueCandidates,
        IssueCapabilities, IssueComment, IssueCommentPage, IssueDetail, IssueErrorKind,
        IssueListing, IssueReactionRequest, IssueReactions, IssueRef, IssueScopeEntry,
        IssueScopeRef, IssueStatus, IssueTemplates, IssueTrackerKind, IssueUrlPattern,
        SetIssueStateRequest, UpdateIssueRequest,
    },
};

mod detail;
mod parse;
mod planning;
mod relationship_writes;
mod relationships;
mod scopes;
mod search;
mod templates;
mod writes;

pub use search::{CHUNK_REPOSITORIES, search_query};
pub use templates::flatten_form;

use detail::ReadIssue;

/// How many issues' details are kept.
const DETAILS_KEPT: usize = 256;
/// How many listing pages are kept.
const PAGES_KEPT: usize = 128;
/// The most pages of one connection drained before the rest is let go.
const DRAINED_PAGES: usize = 50;

/// GitHub Issues on every Forge Host the Server reaches.
#[derive(Clone)]
pub struct GitHubIssues {
    inner: Arc<Inner>,
}

struct Inner {
    forge: Forge,
    clock: ServerClock,
    details: ReadCache<detail::DetailKey, ReadIssue>,
    pages: ReadCache<search::PageKey, search::SearchPage>,
    planning: planning::Rejections,
    dependencies: planning::Rejections,
    hierarchy: planning::Rejections,
}

impl GitHubIssues {
    pub fn new(forge: Forge, clock: ServerClock) -> Self {
        Self {
            inner: Arc::new(Inner {
                details: ReadCache::new(clock.clone(), DETAILS_KEPT, ttl::LAST_GOOD),
                pages: ReadCache::new(clock.clone(), PAGES_KEPT, ttl::LAST_GOOD),
                planning: planning::Rejections::new(planning::REJECTION_TTL),
                dependencies: planning::Rejections::new(planning::REJECTION_TTL),
                hierarchy: planning::Rejections::new(planning::REJECTION_TTL),
                forge,
                clock,
            }),
        }
    }

    /// Remembers `github.com` refusing planning statuses for `ttl` rather
    /// than ten minutes.
    #[must_use]
    pub fn with_planning_rejection_ttl(mut self, ttl: Duration) -> Self {
        Arc::get_mut(&mut self.inner)
            .expect("configured before it is shared")
            .planning = planning::Rejections::new(ttl);
        self
    }

    fn forge(&self) -> &Forge {
        &self.inner.forge
    }

    /// How an operation beginning now asks `host`, at `priority`: with the
    /// credential that speaks for the user there as it begins.
    async fn asking(&self, host: &ForgeHost, priority: Priority) -> Result<Asking, IssueError> {
        Ok(Asking {
            credential: self.forge().credential(host, None).await?,
            host: host.clone(),
            priority,
        })
    }

    /// The GraphQL `query` with `variables`, as `asking` asks.
    async fn graphql(
        &self,
        asking: &Asking,
        query: &str,
        variables: Value,
    ) -> Result<Value, IssueError> {
        Ok(self
            .forge()
            .graphql(asking.graphql(query, variables))
            .await?)
    }

    /// `method` of the REST `path` with `body`, as `asking` asks, answering
    /// its JSON, or why the host would not. No redirect is followed, so a
    /// write reaches the repository its path names or none.
    async fn rest(
        &self,
        asking: &Asking,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, IssueError> {
        let host = &asking.host;
        let answer = self
            .forge()
            .call(
                ApiRequest::send(host.clone(), method, path, body)
                    .priority(asking.priority)
                    .pinned(asking.credential.clone()),
            )
            .await?;
        let said = || {
            serde_json::from_slice::<Value>(&answer.body)
                .ok()
                .and_then(|body| refusal_words(&body))
                .unwrap_or_else(|| format!("{host} answered {}", answer.status))
        };
        let kind = match answer.status {
            200..=299 => None,
            404 | 410 => Some(IssueErrorKind::NotFound),
            403 => Some(IssueErrorKind::Forbidden),
            400 | 422 => Some(IssueErrorKind::InvalidInput),
            _ => Some(IssueErrorKind::UpstreamUnavailable),
        };
        if let Some(kind) = kind {
            return Err(IssueError::new(kind, said()));
        }
        if answer.body.is_empty() {
            return Ok(Value::Null);
        }
        Ok(answer.json::<Value>()?)
    }

    /// Every node of the connection whose first page is `first`, in order,
    /// each next page read as `rest` says.
    async fn drain(
        &self,
        asking: &Asking,
        first: &Value,
        rest: Pages<'_>,
    ) -> Result<Vec<Value>, IssueError> {
        let mut nodes = parse::nodes(first);
        let mut page = first.clone();
        for _ in 0..DRAINED_PAGES {
            let info = &page["pageInfo"];
            if info["hasNextPage"].as_bool() != Some(true) {
                break;
            }
            let Some(after) = info["endCursor"].as_str() else {
                break;
            };
            let mut variables = rest.variables.clone();
            variables["after"] = json!(after);
            let data = self.graphql(asking, rest.query, variables).await?;
            page = data.pointer(rest.pointer).cloned().unwrap_or(Value::Null);
            if page.is_null() {
                return Err(IssueError::new(
                    IssueErrorKind::NotFound,
                    "the issue went away while it was read",
                ));
            }
            nodes.extend(parse::nodes(&page));
        }
        Ok(nodes)
    }

    /// The batch policy reads of `priority` are gathered by.
    fn policy(priority: Priority) -> BatchPolicy {
        match priority {
            Priority::Background => BatchPolicy::BACKGROUND,
            Priority::Interactive | Priority::Broker => BatchPolicy::INTERACTIVE,
        }
    }
}

/// What REST says of a refusal: what each thing it would not take was refused
/// for, where it says, since it calls them all `Validation Failed`; in words
/// anybody may be told.
fn refusal_words(body: &Value) -> Option<String> {
    let each = body["errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|error| error["message"].as_str())
        .collect::<Vec<_>>()
        .join("; ");
    let words = if each.is_empty() {
        body["message"].as_str()?
    } else {
        each.as_str()
    };
    Some(hygiene::refusal(words))
}

/// How one operation asks GitHub, every step of it alike: of which host, with
/// the one credential its first step resolved, and how urgently.
#[derive(Clone)]
struct Asking {
    host: ForgeHost,
    credential: ForgeCredential,
    priority: Priority,
}

impl Asking {
    fn graphql(&self, query: &str, variables: Value) -> ApiRequest {
        ApiRequest::graphql(self.host.clone(), query, variables)
            .priority(self.priority)
            .pinned(self.credential.clone())
    }
}

/// How a connection's pages past its first are read: by `query`, which takes
/// `$after` beside `variables`, the connection lying at `pointer` in its data.
struct Pages<'a> {
    query: &'a str,
    variables: &'a Value,
    pointer: &'a str,
}

/// An issue's place on GitHub: its host, its repository's owner and name,
/// and its number.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Coordinates {
    host: ForgeHost,
    owner: String,
    name: String,
    number: u64,
}

impl Coordinates {
    fn of(issue: &IssueRef) -> Result<Self, IssueError> {
        let (host, owner, name) = repository_of(&issue.scope_ref())?;
        let number = issue.normalized().key.parse::<u64>().map_err(|_| {
            IssueError::new(
                IssueErrorKind::InvalidInput,
                format!("{:?} is no GitHub issue number", issue.key),
            )
        })?;
        Ok(Self {
            host,
            owner,
            name,
            number,
        })
    }

    fn variables(&self) -> Value {
        json!({ "owner": self.owner, "name": self.name, "number": self.number })
    }

    /// The issue, as the protocol names it.
    fn issue(&self) -> IssueRef {
        IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: self.host.as_str().to_owned(),
            site: String::new(),
            scope: self.repository(),
            key: self.number.to_string(),
            connection_id: None,
        }
    }

    /// Its repository, `owner/name`, as its Issue Scope spells it.
    fn repository(&self) -> String {
        format!("{}/{}", self.owner, self.name).to_ascii_lowercase()
    }

    fn issue_path(&self) -> String {
        format!("/repos/{}/{}/issues/{}", self.owner, self.name, self.number)
    }
}

/// The host, owner and name of the repository `scope` names.
fn repository_of(scope: &IssueScopeRef) -> Result<(ForgeHost, String, String), IssueError> {
    if scope.tracker != IssueTrackerKind::GitHub {
        return Err(IssueError::new(
            IssueErrorKind::NotConfigured,
            "that issue is in no GitHub tracker",
        ));
    }
    let host = ForgeHost::parse(&scope.host).ok_or_else(|| {
        IssueError::new(
            IssueErrorKind::NotConfigured,
            format!("{:?} is no forge host", scope.host),
        )
    })?;
    let (owner, name) = scope
        .scope
        .trim()
        .split_once('/')
        .filter(|(owner, name)| {
            crate::forge::is_repository_word(owner) && crate::forge::is_repository_word(name)
        })
        .ok_or_else(|| {
            IssueError::new(
                IssueErrorKind::InvalidInput,
                format!("{:?} is no GitHub repository", scope.scope),
            )
        })?;
    Ok((host, owner.to_owned(), name.to_owned()))
}

/// What a GitHub tracker offers, whoever asks.
fn capabilities() -> IssueCapabilities {
    IssueCapabilities {
        labels: true,
        assignees: true,
        reactions: true,
        comments: true,
        templates: true,
        rich_text_edit: true,
        assignee_search: false,
        sub_issues: true,
        dependencies: true,
    }
}

/// `error` as a cached read carries it.
fn forge_error(error: IssueError) -> ForgeError {
    let kind = match error.kind {
        IssueErrorKind::NotConfigured => ForgeErrorKind::NotConfigured,
        IssueErrorKind::HostDisabled => ForgeErrorKind::HostDisabled,
        IssueErrorKind::Unauthenticated => ForgeErrorKind::Unauthenticated,
        IssueErrorKind::Forbidden => ForgeErrorKind::Forbidden,
        IssueErrorKind::RateLimited {
            retry_at,
            secondary,
        } => ForgeErrorKind::RateLimited {
            retry_at,
            secondary,
        },
        IssueErrorKind::NotFound => ForgeErrorKind::NotFound,
        IssueErrorKind::UnsupportedFeature => ForgeErrorKind::UnsupportedHostFeature,
        _ => ForgeErrorKind::UpstreamUnavailable,
    };
    ForgeError::new(kind, error.message)
}

#[async_trait]
impl IssueTrackerService for GitHubIssues {
    fn kind(&self) -> IssueTrackerKind {
        IssueTrackerKind::GitHub
    }

    fn display_key(&self, issue: &IssueRef) -> String {
        format!("#{}", issue.key)
    }

    fn web_url(&self, issue: &IssueRef) -> String {
        format!(
            "https://{}/{}/issues/{}",
            issue.host, issue.scope, issue.key
        )
    }

    async fn url_patterns(&self) -> Vec<IssueUrlPattern> {
        self.forge()
            .enabled_hosts()
            .await
            .into_iter()
            .map(|host| IssueUrlPattern {
                tracker: IssueTrackerKind::GitHub,
                pattern: format!("https://{host}/{{scope}}/issues/{{key}}"),
                host: host.as_str().to_owned(),
            })
            .collect()
    }

    async fn resolve_url(&self, url: &str) -> Option<(IssueRef, String)> {
        scopes::resolve_url(url, &self.forge().enabled_hosts().await)
    }

    async fn scopes(
        &self,
        repositories: &[WorkspaceRepository],
        priority: Priority,
    ) -> Vec<IssueScopeEntry> {
        self.derive_scopes(repositories, priority).await
    }

    async fn list(&self, query: ListQuery<'_>, priority: Priority) -> IssueListing {
        self.search(query, priority).await
    }

    async fn detail(
        &self,
        issue: &IssueRef,
        include_timeline: bool,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        Ok(self
            .read_issue(issue, include_timeline, priority)
            .await?
            .detail)
    }

    async fn relationships(
        &self,
        issue: &IssueRef,
        cursors: &std::collections::BTreeMap<String, String>,
        priority: Priority,
    ) -> Result<crate::protocol::IssueRelationships, IssueError> {
        let at = Coordinates::of(issue)?;
        let asking = self.asking(&at.host, priority).await?;
        self.read_relationships(&asking, &at, cursors).await
    }

    async fn parent(
        &self,
        issue: &IssueRef,
        priority: Priority,
    ) -> Result<Option<IssueRef>, IssueError> {
        let at = Coordinates::of(issue)?;
        let asking = self.asking(&at.host, priority).await?;
        self.current_parent_ref(&asking, &at).await
    }

    async fn detail_to_change(
        &self,
        issue: &IssueRef,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let coordinates = Coordinates::of(issue)?;
        let asking = self.asking(&coordinates.host, priority).await?;
        self.forget_issue(&asking, &coordinates);
        Ok(self.read_written(issue, priority).await?.detail)
    }

    async fn statuses(&self, issues: &[IssueRef], priority: Priority) -> Vec<IssueStatus> {
        self.read_statuses(issues, priority).await
    }

    async fn comments(
        &self,
        issue: &IssueRef,
        cursor: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCommentPage, IssueError> {
        self.read_comments(issue, cursor, priority).await
    }

    async fn candidates(
        &self,
        scope: &IssueScopeRef,
        query: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCandidates, IssueError> {
        self.read_candidates(scope, query, priority).await
    }

    async fn templates(
        &self,
        scope: &IssueScopeRef,
        priority: Priority,
    ) -> Result<IssueTemplates, IssueError> {
        self.read_templates(scope, priority).await
    }

    async fn create(
        &self,
        request: &CreateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        self.create_issue(request, priority).await
    }

    async fn update(
        &self,
        request: &UpdateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        self.update_issue(request, priority).await
    }

    async fn set_state(
        &self,
        request: &SetIssueStateRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        self.move_issue(request, priority).await
    }

    async fn comment(
        &self,
        request: &CommentOnIssueRequest,
        priority: Priority,
    ) -> Result<IssueComment, IssueError> {
        self.comment_on_issue(request, priority).await
    }

    async fn react(
        &self,
        request: &IssueReactionRequest,
        priority: Priority,
    ) -> Result<IssueReactions, IssueError> {
        self.react_to(request, priority).await
    }
}
