//! Reading a GitHub issue whole, its comments, how many issues stand at
//! once, and whom an issue may be assigned to.
//!
//! An issue's labels, assignees and closing pull requests are read to the
//! end before its detail is answered, page after page: a write that
//! replaces them works from the whole of them, never from a first page that
//! would drop the rest. A pull request that only mentions the issue stands
//! beside those that close it, as not closing it. Its comments are read
//! newest first, a hundred at a time, and shown oldest first.

use futures_util::future::join_all;
use serde_json::{Value, json};

use super::{Asking, Coordinates, GitHubIssues, Pages, forge_error, parse, planning::Planning};
use crate::{
    forge::{BatchNode, Cached, Priority, cache::ttl},
    issues::IssueError,
    protocol::{
        IssueCandidates, IssueCommentPage, IssueDetail, IssueErrorKind, IssueEvent, IssueEventKind,
        IssueLinkedPullRequest, IssueRef, IssueScopeRef, IssueStateCategory, IssueStatus,
        IssueSummary, IssueViewerPermissions,
    },
};

/// What a detail is kept by: the credential it was read with, the issue, and
/// whether its timeline was read too.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct DetailKey {
    fingerprint: String,
    issue: IssueRef,
    timeline: bool,
}

/// An issue as read: its detail, its timeline where that was asked for; its GraphQL node id,
/// which a reaction names it by; and its planning status, where it has one.
#[derive(Clone, Debug)]
pub(super) struct ReadIssue {
    pub(super) detail: IssueDetail,
    pub(super) node_id: String,
    pub(super) planning: Option<Planning>,
}

const ACTOR: &str = "actor { login avatarUrl ... on User { id name } }";
const PULL_REQUEST: &str = "number title url state repository { nameWithOwner }";

/// What else happens to an issue that its reader should see happened, though
/// Shaman has no kind of its own for it: each by its timeline item type and
/// its GraphQL type, and each one every GitHub Enterprise Server still
/// supported knows, since one it did not would have it refuse the whole read.
/// What is left out — comments, read on their own, and who was mentioned or
/// subscribed — would crowd the rest from a timeline read a hundred at a time.
const OTHER_EVENTS: [(&str, &str); 11] = [
    ("MILESTONED_EVENT", "MilestonedEvent"),
    ("DEMILESTONED_EVENT", "DemilestonedEvent"),
    ("LOCKED_EVENT", "LockedEvent"),
    ("UNLOCKED_EVENT", "UnlockedEvent"),
    ("PINNED_EVENT", "PinnedEvent"),
    ("UNPINNED_EVENT", "UnpinnedEvent"),
    ("TRANSFERRED_EVENT", "TransferredEvent"),
    ("MARKED_AS_DUPLICATE_EVENT", "MarkedAsDuplicateEvent"),
    ("UNMARKED_AS_DUPLICATE_EVENT", "UnmarkedAsDuplicateEvent"),
    ("CONNECTED_EVENT", "ConnectedEvent"),
    ("DISCONNECTED_EVENT", "DisconnectedEvent"),
];

/// The issue whole, but its connections' later pages and its planning
/// statuses; and without its timeline, where that is not asked for, the pull
/// requests that mention it all the same, which only a timeline holds.
fn detail_query() -> String {
    format!(
        "query IssueDetail($owner: String!, $name: String!, $number: Int!, $timeline: Boolean!) {{ \
         repository(owner: $owner, name: $name) {{ viewerPermission \
         issue(number: $number) {{ id number title body state stateReason url createdAt updatedAt closedAt \
         locked viewerCanUpdate viewerCanReact viewerDidAuthor \
         author {{ login avatarUrl ... on User {{ id name }} }} \
         repository {{ nameWithOwner }} \
         {reactions} \
         labels(first: 100) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ name color description }} }} \
         assignees(first: 100) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ id login name avatarUrl }} }} \
         closedByPullRequestsReferences(first: 100, includeClosedPrs: true) {{ \
         pageInfo {{ hasNextPage endCursor }} nodes {{ {PULL_REQUEST} }} }} \
         comments(last: 100) {{ totalCount pageInfo {{ hasPreviousPage startCursor }} nodes {{ {comment} }} }} \
         timelineItems(last: 100, itemTypes: [CLOSED_EVENT, REOPENED_EVENT, LABELED_EVENT, \
         UNLABELED_EVENT, ASSIGNED_EVENT, UNASSIGNED_EVENT, RENAMED_TITLE_EVENT, REFERENCED_EVENT, \
         CROSS_REFERENCED_EVENT, {OTHER_EVENTS}]) @include(if: $timeline) {{ nodes {{ __typename \
         ... on ClosedEvent {{ {ACTOR} createdAt stateReason }} \
         ... on ReopenedEvent {{ {ACTOR} createdAt }} \
         ... on LabeledEvent {{ {ACTOR} createdAt label {{ name }} }} \
         ... on UnlabeledEvent {{ {ACTOR} createdAt label {{ name }} }} \
         ... on AssignedEvent {{ {ACTOR} createdAt assignee {{ ... on Actor {{ login }} }} }} \
         ... on UnassignedEvent {{ {ACTOR} createdAt assignee {{ ... on Actor {{ login }} }} }} \
         ... on RenamedTitleEvent {{ {ACTOR} createdAt previousTitle currentTitle }} \
         ... on ReferencedEvent {{ {ACTOR} createdAt commit {{ url messageHeadline }} }} \
         ... on CrossReferencedEvent {{ {ACTOR} createdAt source {{ __typename \
         ... on PullRequest {{ {PULL_REQUEST} }} ... on Issue {{ number title url repository {{ nameWithOwner }} }} }} }} \
         {others} }} }} \
         mentions: timelineItems(last: 100, itemTypes: [CROSS_REFERENCED_EVENT]) @skip(if: $timeline) {{ \
         nodes {{ __typename ... on CrossReferencedEvent {{ source {{ __typename \
         ... on PullRequest {{ {PULL_REQUEST} }} }} }} }} }} }} }} }}",
        OTHER_EVENTS = OTHER_EVENTS.map(|(item, _)| item).join(", "),
        others = OTHER_EVENTS
            .map(|(_, event)| format!("... on {event} {{ {ACTOR} createdAt }}"))
            .join(" "),
        reactions = parse::REACTION_FIELDS,
        comment = parse::COMMENT_FIELDS,
    )
}

/// The query reading the next page of the issue's connection `field`,
/// `arguments` beside its own, selecting `nodes`.
fn issue_page_query(field: &str, arguments: &str, nodes: &str) -> String {
    format!(
        "query IssueConnectionPage($owner: String!, $name: String!, $number: Int!, $after: String) {{ \
         repository(owner: $owner, name: $name) {{ issue(number: $number) {{ \
         {field}(first: 100, after: $after{arguments}) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ {nodes} }} }} \
         }} }} }}"
    )
}

const COMMENTS_QUERY: &str = "query IssueComments($owner: String!, $name: String!, $number: Int!, $before: String) { \
     repository(owner: $owner, name: $name) { issue(number: $number) { \
     comments(last: 100, before: $before) { pageInfo { hasPreviousPage startCursor } nodes { COMMENT } } } } }";

const LABELS_PAGE: &str = "query RepositoryLabels($owner: String!, $name: String!, $after: String) { \
     repository(owner: $owner, name: $name) { \
     labels(first: 100, after: $after) { pageInfo { hasNextPage endCursor } nodes { name color description } } } }";

const CANDIDATES_QUERY: &str = "query IssueCandidates($owner: String!, $name: String!, $query: String) { \
     repository(owner: $owner, name: $name) { \
     assignableUsers(first: 100, query: $query) { nodes { id login name avatarUrl } } \
     labels(first: 100) { pageInfo { hasNextPage endCursor } nodes { name color description } } } }";

/// Whether `permission`, a repository's `viewerPermission`, lets its holder
/// triage issues: label, assign, close and reopen them.
fn triages(permission: &str) -> bool {
    matches!(permission, "ADMIN" | "MAINTAIN" | "WRITE" | "TRIAGE")
}

/// A timeline event as the protocol shows it: one Shaman has no kind for as
/// [`IssueEventKind::Unknown`], saying who did something and when. None is
/// ever [`IssueEventKind::StateChanged`]: GitHub's timeline has no item for
/// an issue's planning status changing.
fn event(node: &Value) -> Option<IssueEvent> {
    let kind = match node["__typename"].as_str()? {
        "ClosedEvent" => IssueEventKind::Closed,
        "ReopenedEvent" => IssueEventKind::Reopened,
        "LabeledEvent" => IssueEventKind::Labeled,
        "UnlabeledEvent" => IssueEventKind::Unlabeled,
        "AssignedEvent" => IssueEventKind::Assigned,
        "UnassignedEvent" => IssueEventKind::Unassigned,
        "RenamedTitleEvent" => IssueEventKind::Renamed,
        "ReferencedEvent" | "CrossReferencedEvent" => IssueEventKind::Referenced,
        _ => IssueEventKind::Unknown,
    };
    let source = &node["source"];
    let commit = &node["commit"];
    Some(IssueEvent {
        kind,
        actor: parse::user(&node["actor"]),
        at: parse::timestamp(&node["createdAt"]),
        label: parse::optional_text(&node["label"]["name"]),
        assignee: parse::optional_text(&node["assignee"]["login"]),
        previous_title: parse::optional_text(&node["previousTitle"]),
        title: parse::optional_text(&node["currentTitle"]),
        state: (kind == IssueEventKind::Closed)
            .then(|| parse::state("CLOSED", node["stateReason"].as_str())),
        source_url: parse::optional_text(&source["url"])
            .or_else(|| parse::optional_text(&commit["url"])),
        source_title: parse::optional_text(&source["title"])
            .or_else(|| parse::optional_text(&commit["messageHeadline"])),
    })
}

/// A pull request an issue names, its key shown within the issue's own
/// scope as `#123` and elsewhere as `owner/name#123`.
fn pull_request(node: &Value, scope: &str, closes_issue: bool) -> Option<IssueLinkedPullRequest> {
    let number = node["number"].as_u64()?;
    let repository = node["repository"]["nameWithOwner"]
        .as_str()
        .unwrap_or(scope)
        .to_owned();
    Some(IssueLinkedPullRequest {
        url: parse::text(&node["url"]),
        display_key: if repository.eq_ignore_ascii_case(scope) {
            format!("#{number}")
        } else {
            format!("{repository}#{number}")
        },
        title: parse::text(&node["title"]),
        state: crate::forge::pull_requests::pull_request_state(&node["state"]),
        closes_issue,
    })
}

impl GitHubIssues {
    /// `issue` as last read with the credential speaking for the user on
    /// its host, while fresh — a minute while open, ten once closed — or
    /// read now, the last good answer standing in while it is read again. Its
    /// timeline is asked for only where `timeline`.
    pub(super) async fn read_issue(
        &self,
        issue: &IssueRef,
        timeline: bool,
        priority: Priority,
    ) -> Result<ReadIssue, IssueError> {
        Ok(self
            .cached_issue(issue, timeline, priority)
            .await?
            .into_value())
    }

    /// `issue` as GitHub stands by it since it was last written: never the
    /// answer a read before that write gave, should this one fail.
    pub(super) async fn read_written(
        &self,
        issue: &IssueRef,
        priority: Priority,
    ) -> Result<ReadIssue, IssueError> {
        match self.cached_issue(issue, true, priority).await? {
            Cached::Stale { because, .. } => Err(because.into()),
            read => Ok(read.into_value()),
        }
    }

    async fn cached_issue(
        &self,
        issue: &IssueRef,
        timeline: bool,
        priority: Priority,
    ) -> Result<Cached<ReadIssue>, IssueError> {
        let coordinates = Coordinates::of(issue)?;
        let asking = self.asking(&coordinates.host, priority).await?;
        let key = DetailKey {
            fingerprint: asking.credential.fingerprint().to_owned(),
            issue: issue.normalized(),
            timeline,
        };
        let this = self.clone();
        let read = self
            .inner
            .details
            .get_revalidating(
                key,
                |read: &ReadIssue| {
                    if read.detail.summary.state.category == IssueStateCategory::Open {
                        ttl::OPEN_DETAIL
                    } else {
                        ttl::SETTLED
                    }
                },
                move || async move {
                    this.load_issue(&asking, &coordinates, timeline)
                        .await
                        .map_err(forge_error)
                },
            )
            .await?;
        Ok(read)
    }

    /// Forgets what was read of the issue at `coordinates` with `asking`'s
    /// credential, and every listing, after it was written.
    pub(super) fn forget_issue(&self, asking: &Asking, coordinates: &Coordinates) {
        for timeline in [false, true] {
            self.inner.details.invalidate(&DetailKey {
                fingerprint: asking.credential.fingerprint().to_owned(),
                issue: coordinates.issue(),
                timeline,
            });
        }
        self.inner.pages.invalidate_all();
    }

    /// Reads the issue at `coordinates` now, its connections drained.
    pub(super) async fn load_issue(
        &self,
        asking: &Asking,
        coordinates: &Coordinates,
        timeline: bool,
    ) -> Result<ReadIssue, IssueError> {
        let variables = coordinates.variables();
        let query = detail_query();
        let mut asked = variables.clone();
        asked["timeline"] = json!(timeline);
        let (data, planning) = tokio::join!(
            self.graphql(asking, &query, asked),
            self.planning(asking, coordinates),
        );
        let data = data?;
        let repository = &data["repository"];
        let node = &repository["issue"];
        if node.is_null() {
            return Err(IssueError::new(
                IssueErrorKind::NotFound,
                format!(
                    "{}/{} has no issue #{} this credential can see",
                    coordinates.owner, coordinates.name, coordinates.number
                ),
            ));
        }
        let scope = coordinates.repository();
        let drain = |field: &'static str, arguments: &'static str, nodes: String| {
            let first = node[field].clone();
            let variables = variables.clone();
            async move {
                let rest = Pages {
                    query: &issue_page_query(field, arguments, &nodes),
                    variables: &variables,
                    pointer: &format!("/repository/issue/{field}"),
                };
                self.drain(asking, &first, rest).await
            }
        };
        let labels = drain("labels", "", "name color description".to_owned()).await?;
        let assignees = drain("assignees", "", "id login name avatarUrl".to_owned()).await?;
        let closing = drain(
            "closedByPullRequestsReferences",
            ", includeClosedPrs: true",
            PULL_REQUEST.to_owned(),
        )
        .await?;

        let mut summary: IssueSummary = parse::summary(node, &asking.host).ok_or_else(|| {
            IssueError::new(
                IssueErrorKind::UpstreamUnavailable,
                "GitHub answered no issue",
            )
        })?;
        summary.labels = labels.iter().filter_map(parse::label).collect();
        summary.assignees = assignees.iter().filter_map(parse::user).collect();
        summary.comment_count = node["comments"]["totalCount"].as_u64().unwrap_or_default();

        let timeline_nodes = parse::nodes(&node["timelineItems"]);
        let mut linked_pull_requests = closing
            .iter()
            .filter_map(|pull| pull_request(pull, &scope, true))
            .collect::<Vec<_>>();
        for source in timeline_nodes
            .iter()
            .chain(&parse::nodes(&node["mentions"]))
            .filter(|item| item["__typename"] == "CrossReferencedEvent")
            .map(|item| &item["source"])
            .filter(|source| source["__typename"] == "PullRequest")
        {
            if let Some(mentioned) = pull_request(source, &scope, false)
                && !linked_pull_requests
                    .iter()
                    .any(|known| known.url == mentioned.url)
            {
                linked_pull_requests.push(mentioned);
            }
        }

        let comments = &node["comments"];
        let permission = repository["viewerPermission"].as_str().unwrap_or("READ");
        let triage = triages(permission);
        let authored = node["viewerDidAuthor"].as_bool().unwrap_or(false);
        let locked = node["locked"].as_bool().unwrap_or(false);
        let viewer_permissions = IssueViewerPermissions {
            can_edit: node["viewerCanUpdate"].as_bool().unwrap_or(false),
            can_comment: !locked || triage,
            can_set_state: match &planning {
                Some(planning) => planning.settable,
                None => triage || authored,
            },
            can_label: triage,
            can_assign: triage,
            can_react: node["viewerCanReact"].as_bool().unwrap_or(false),
            can_edit_relationships: triage,
        };
        let states = match &planning {
            Some(planning) => {
                summary.state = planning.current.clone();
                planning.states()
            }
            None => parse::standard_states(&summary.state),
        };
        Ok(ReadIssue {
            node_id: parse::text(&node["id"]),
            planning,
            detail: IssueDetail {
                summary,
                body: parse::text(&node["body"]),
                states,
                capabilities: super::capabilities(),
                viewer_permissions,
                comment_audiences: Vec::new(),
                linked_pull_requests,
                reactions: parse::reaction_groups(&node["reactionGroups"]),
                comments: parse::nodes(comments)
                    .iter()
                    .filter_map(parse::comment)
                    .collect(),
                comments_cursor: (comments["pageInfo"]["hasPreviousPage"].as_bool() == Some(true))
                    .then(|| parse::optional_text(&comments["pageInfo"]["startCursor"]))
                    .flatten(),
                timeline: timeline_nodes.iter().filter_map(event).collect(),
                closed_at: parse::optional_text(&node["closedAt"])
                    .map(|_| parse::timestamp(&node["closedAt"])),
                relationship_errors: Vec::new(),
            },
        })
    }

    /// The hundred comments of `issue` before `cursor`, or its latest
    /// hundred, oldest first.
    pub(super) async fn read_comments(
        &self,
        issue: &IssueRef,
        cursor: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCommentPage, IssueError> {
        let coordinates = Coordinates::of(issue)?;
        let mut variables = coordinates.variables();
        variables["before"] = json!(cursor);
        let data = self
            .graphql(
                &self.asking(&coordinates.host, priority).await?,
                &COMMENTS_QUERY.replace("COMMENT", parse::COMMENT_FIELDS),
                variables,
            )
            .await?;
        let comments = &data["repository"]["issue"]["comments"];
        if comments.is_null() {
            return Err(IssueError::new(IssueErrorKind::NotFound, "no such issue"));
        }
        Ok(IssueCommentPage {
            comments: parse::nodes(comments)
                .iter()
                .filter_map(parse::comment)
                .collect(),
            cursor: (comments["pageInfo"]["hasPreviousPage"].as_bool() == Some(true))
                .then(|| parse::optional_text(&comments["pageInfo"]["startCursor"]))
                .flatten(),
        })
    }

    /// How each of `issues` stands, each read as a node of an aliased batch
    /// so many go out as one request, and each failing alone. Each stands as
    /// one of the standard states: a planning status named in a batch would
    /// have a host without them refuse the whole of it.
    pub(super) async fn read_statuses(
        &self,
        issues: &[IssueRef],
        priority: Priority,
    ) -> Vec<IssueStatus> {
        join_all(issues.iter().map(|issue| async move {
            let failed = |error: IssueError| IssueStatus {
                issue: issue.clone(),
                title: None,
                state: None,
                error: Some(error.kind),
            };
            let coordinates = match Coordinates::of(issue) {
                Ok(coordinates) => coordinates,
                Err(error) => return failed(error),
            };
            let node = BatchNode::new(
                "repository(owner: $owner, name: $name) { issue(number: $number) { title state stateReason } }",
            )
            .variable("owner", "String!", coordinates.owner.clone())
            .variable("name", "String!", coordinates.name.clone())
            .variable("number", "Int!", coordinates.number);
            let answer = self
                .forge()
                .batched(&coordinates.host, priority, Self::policy(priority), node, None)
                .await;
            match answer {
                Ok(repository) if !repository["issue"].is_null() => {
                    let node = &repository["issue"];
                    IssueStatus {
                        issue: issue.clone(),
                        title: parse::optional_text(&node["title"]),
                        state: Some(parse::state(
                            node["state"].as_str().unwrap_or("OPEN"),
                            node["stateReason"].as_str(),
                        )),
                        error: None,
                    }
                }
                Ok(_) => failed(IssueError::new(IssueErrorKind::NotFound, "no such issue")),
                Err(error) => failed(error.into()),
            }
        }))
        .await
    }

    /// Whom an issue in `scope` may be assigned to — those matching `query`
    /// where one is given — and every label it may carry.
    pub(super) async fn read_candidates(
        &self,
        scope: &IssueScopeRef,
        query: Option<&str>,
        priority: Priority,
    ) -> Result<IssueCandidates, IssueError> {
        let (host, owner, name) = super::repository_of(scope)?;
        let query = query.map(str::trim).filter(|query| !query.is_empty());
        let asking = self.asking(&host, priority).await?;
        let data = self
            .graphql(
                &asking,
                CANDIDATES_QUERY,
                json!({ "owner": owner, "name": name, "query": query }),
            )
            .await?;
        let repository = &data["repository"];
        if repository.is_null() {
            return Err(IssueError::new(
                IssueErrorKind::NotFound,
                "no such repository",
            ));
        }
        let labels = self
            .drain(
                &asking,
                &repository["labels"],
                Pages {
                    query: LABELS_PAGE,
                    variables: &json!({ "owner": owner, "name": name }),
                    pointer: "/repository/labels",
                },
            )
            .await?;
        Ok(IssueCandidates {
            assignees: parse::nodes(&repository["assignableUsers"])
                .iter()
                .filter_map(parse::user)
                .collect(),
            labels: labels.iter().filter_map(parse::label).collect(),
            assignee_search: query.is_some(),
        })
    }
}
