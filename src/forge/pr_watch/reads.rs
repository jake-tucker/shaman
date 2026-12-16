//! A pull request read as a Watch looks at it (ADR-0111): the fingerprint
//! that says cheaply whether anything moved, many in one request; the pull
//! request with every check of its head commit; and everything said on it.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{CheckRun, CheckStatus, QueueRemoval, Remark, WatchedCheck, WatchedPullRequest};
use crate::{
    forge::{
        ApiRequest, BatchNode, BatchPolicy, Cached, FRESHNESS_CEILING, Forge, ForgeError,
        ForgeHost, Priority, PullRequestDetail,
        cache::ttl,
        pull_requests::{PULL_REQUEST_FIELDS, detail_of, moment, owner_and_name},
    },
    protocol::{ForgeErrorKind, PullRequestMergeability, PullRequestRef},
};

/// The most pages of anything read whole: past it what was read is not
/// trusted to be whole.
const MOST_PAGES: usize = 50;

/// What a check of a head commit is read by. An older Enterprise Server may
/// not know `isRequired`, and a field a host does not know fails the whole
/// read, so it is asked of GitHub's own cloud alone.
fn check_fields(host: &ForgeHost) -> String {
    let required = if host.is_github_cloud() {
        "isRequired(pullRequestNumber: $number)"
    } else {
        ""
    };
    format!(
        "pageInfo {{ hasNextPage endCursor }} nodes {{ __typename \
         ... on StatusContext {{ context state targetUrl createdAt {required} }} \
         ... on CheckRun {{ databaseId name status conclusion startedAt completedAt detailsUrl {required} \
         checkSuite {{ workflowRun {{ databaseId event runNumber workflow {{ id name }} }} }} }} }}"
    )
}

/// The first page of the checks of a pull request's head commit, under
/// `head`.
fn first_checks(host: &ForgeHost) -> String {
    format!(
        "head: commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ contexts(first: 100) \
         {{ {} }} }} }} }} }}",
        check_fields(host)
    )
}

pub(crate) const COMMENT_FIELDS: &str =
    "id body createdAt updatedAt lastEditedAt url isMinimized author { login }";

/// What moved in a pull request since it was last read shows as one of these
/// having changed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Fingerprint {
    /// Its state, head, standing to merge, and how many checks stand in each
    /// state.
    pub(crate) status: String,
    /// How much was said on it, and when any of it was last edited. An edit
    /// within a review's thread does not show.
    pub(crate) remarks: String,
}

/// An open, merged or closed pull request as a Watch read it.
#[derive(Clone, Debug)]
pub(crate) struct WatchRead {
    pub(crate) detail: PullRequestDetail,
    pub(crate) watched: WatchedPullRequest,
    pub(crate) merge_commit: Option<String>,
}

/// A pull request with every check of its head commit, as a person reads
/// them by name.
#[derive(Clone, Debug)]
pub(crate) struct PullRequestChecks {
    pub(crate) detail: PullRequestDetail,
    pub(crate) checks: Vec<WatchedCheck>,
}

impl WatchRead {
    /// Whether what it found may move with nothing in a fingerprint saying
    /// so, checks running or the host still working out whether it merges.
    pub(crate) fn in_flight(&self) -> bool {
        self.watched.approvals_unread
            || self.watched.mergeability == PullRequestMergeability::Computing
            || self
                .watched
                .checks
                .iter()
                .any(|check| check.status == CheckStatus::Pending)
    }
}

fn string(node: &Value, field: &str) -> Option<String> {
    node.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

pub(crate) fn nodes(connection: &Value) -> impl Iterator<Item = &Value> {
    connection["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| !node.is_null())
}

/// Where the next page of `connection` begins, where it has one.
pub(crate) fn next_page(connection: &Value) -> Option<String> {
    let page = &connection["pageInfo"];
    page["hasNextPage"]
        .as_bool()
        .unwrap_or_default()
        .then(|| string(page, "endCursor"))
        .flatten()
}

fn no_pull_request(pull_request: &PullRequestRef) -> ForgeError {
    ForgeError::new(
        ForgeErrorKind::NotFound,
        format!(
            "{} has no pull request #{} in {}",
            pull_request.host, pull_request.number, pull_request.repository
        ),
    )
}

pub(crate) fn host_of(pull_request: &PullRequestRef) -> Result<ForgeHost, ForgeError> {
    ForgeHost::parse(&pull_request.host).ok_or_else(|| {
        ForgeError::new(
            ForgeErrorKind::NotConfigured,
            "the pull request's host is none a name can reach",
        )
    })
}

impl Forge {
    /// Reads `selection` of `pull_request`, with `after` as its `$after`, in
    /// a batch with whatever else is asked of its host meanwhile.
    pub(crate) async fn pull_request_field(
        &self,
        pull_request: &PullRequestRef,
        selection: &str,
        after: Option<&str>,
        priority: Priority,
    ) -> Result<Value, ForgeError> {
        let (owner, name) = owner_and_name(&pull_request.repository)?;
        let mut node = BatchNode::new(format!(
            "repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ \
             {selection} }} }}"
        ))
        .variable("owner", "String!", owner)
        .variable("name", "String!", name)
        .variable("number", "Int!", pull_request.number);
        if selection.contains("$after") {
            node = node.variable("after", "String", after);
        }
        let mut answer = self
            .batched(
                &host_of(pull_request)?,
                priority,
                BatchPolicy::SUMMARY,
                node,
                None,
            )
            .await?;
        match answer["pullRequest"].take() {
            Value::Null => Err(no_pull_request(pull_request)),
            read => Ok(read),
        }
    }

    /// What says whether `pull_request` moved since it was last read.
    pub(crate) async fn watch_fingerprint(
        &self,
        pull_request: &PullRequestRef,
    ) -> Result<Fingerprint, ForgeError> {
        let cloud = host_of(pull_request)?.is_github_cloud();
        // Most recently updated first, as an edit updates a comment, so an
        // old one edited is in the page. `filteredCount` counts the kind
        // asked for, where `totalCount` would count every kind.
        let queue = if cloud {
            "mergeQueueRemovals: timelineItems(itemTypes: [REMOVED_FROM_MERGE_QUEUE_EVENT]) { \
             filteredCount }"
        } else {
            ""
        };
        let read = self
            .pull_request_field(
                pull_request,
                &format!(
                    "state mergeable mergeStateStatus headRefOid \
                     comments(first: 100, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ \
                     totalCount nodes {{ lastEditedAt }} }} \
                     reviews(last: 100) {{ totalCount nodes {{ lastEditedAt }} }} \
                     reviewThreads {{ totalCount }} {queue} \
                     commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ contexts {{ \
                     checkRunCountsByState {{ state count }} \
                     statusContextCountsByState {{ state count }} }} }} }} }} }}"
                ),
                None,
                Priority::Background,
            )
            .await?;
        Ok(fingerprint_of(&read))
    }

    /// `pull_request` as a Watch looks at it, read now: where it stands, and
    /// every check of its head commit, the workflows waiting for approval or
    /// for a runner among them.
    pub(crate) async fn watched_pull_request(
        &self,
        pull_request: &PullRequestRef,
        priority: Priority,
    ) -> Result<WatchRead, ForgeError> {
        self.looked_at(pull_request, "", priority)
            .await
            .map(|(read, _)| read)
    }

    /// [`Self::watched_pull_request`] for a reader of `priority`, selecting
    /// `more` beside, which is answered as the host gave it.
    pub(crate) async fn looked_at(
        &self,
        pull_request: &PullRequestRef,
        more: &str,
        priority: Priority,
    ) -> Result<(WatchRead, Value), ForgeError> {
        let host = host_of(pull_request)?;
        let queue = if host.is_github_cloud() {
            "mergeQueueRemovals: timelineItems(last: 1, itemTypes: \
             [REMOVED_FROM_MERGE_QUEUE_EVENT]) { nodes { ... on RemovedFromMergeQueueEvent { id \
             createdAt reason } } }"
        } else {
            ""
        };
        let read = self
            .pull_request_field(
                pull_request,
                &format!(
                    "{PULL_REQUEST_FIELDS} {more} mergeStateStatus mergeCommit {{ oid }} {queue} {}",
                    first_checks(&host)
                ),
                None,
                priority,
            )
            .await?;
        let detail = detail_of(
            &read,
            &host,
            &pull_request.repository,
            self.inner.clock.now(),
        )?;
        let merge_commit = read
            .pointer("/mergeCommit/oid")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let (checks, approvals_unread) = self
            .every_check(&host, pull_request, &read, &detail, priority)
            .await?;
        // Whom it speaks for is only for telling the Agent's own remarks
        // from others', for which its author stands in.
        let viewer = match self.credential(&host, None).await {
            Ok(credential) => self
                .viewer(&credential, priority)
                .await
                .ok()
                .and_then(|viewer| viewer.into_value()),
            Err(_) => None,
        };
        let rebase_required = match read["mergeStateStatus"].as_str() {
            None | Some("UNKNOWN") => None,
            Some(status) => Some(status == "BEHIND"),
        };
        let watched = WatchedPullRequest {
            head_sha: Some(detail.head_sha.clone()).filter(|sha| !sha.is_empty()),
            checks,
            approvals_unread,
            mergeability: detail.snapshot.mergeability,
            rebase_required,
            queue_removal: nodes(&read["mergeQueueRemovals"])
                .last()
                .and_then(|removal| {
                    Some(QueueRemoval {
                        id: string(removal, "id")?,
                        removed_at: moment(removal["createdAt"].as_str()?)?,
                        reason: string(removal, "reason"),
                    })
                }),
            author: detail.snapshot.author.clone(),
            viewer,
        };
        Ok((
            WatchRead {
                detail,
                watched,
                merge_commit,
            },
            read,
        ))
    }

    /// Every check of the head commit of `pull_request`, `read` holding the
    /// first page of them and `detail` what else it said: the workflows
    /// waiting for approval or for a runner among them, and whether those
    /// could not be read.
    async fn every_check(
        &self,
        host: &ForgeHost,
        pull_request: &PullRequestRef,
        read: &Value,
        detail: &PullRequestDetail,
        priority: Priority,
    ) -> Result<(Vec<WatchedCheck>, bool), ForgeError> {
        let mut contexts = Vec::new();
        let fields = check_fields(host);
        let mut connection = read
            .pointer("/head/nodes/0/commit/statusCheckRollup/contexts")
            .cloned()
            .unwrap_or_default();
        let mut pages = 1;
        loop {
            let next = next_page(&connection);
            contexts.extend(nodes(&connection).cloned());
            let Some(next) = next.filter(|_| pages < MOST_PAGES) else {
                break;
            };
            pages += 1;
            let page = self
                .pull_request_field(
                    pull_request,
                    &format!(
                        "headRefOid head: commits(last: 1) {{ nodes {{ commit {{ \
                         statusCheckRollup {{ contexts(first: 100, after: $after) {{ {fields} }} \
                         }} }} }} }}"
                    ),
                    Some(&next),
                    priority,
                )
                .await?;
            if page["headRefOid"] != read["headRefOid"] {
                // Pushed between the pages, whose checks are then of two
                // commits: read again by the next sweep.
                return Err(ForgeError::new(
                    ForgeErrorKind::UpstreamUnavailable,
                    "the pull request was pushed to while its checks were read",
                ));
            }
            connection = page
                .pointer("/head/nodes/0/commit/statusCheckRollup/contexts")
                .cloned()
                .unwrap_or_default();
        }
        let mut checks = checks_of(&contexts);
        let open = detail.snapshot.state == crate::protocol::PullRequestState::Open;
        let mut approvals_unread = false;
        if open && !detail.head_sha.is_empty() {
            match self
                .pull_request_runs(host, pull_request, &detail.head_sha, priority)
                .await
            {
                Ok(runs) => with_workflow_runs(
                    &mut checks,
                    &runs,
                    pull_request.number,
                    &detail.snapshot.head_branch,
                ),
                // A host that keeps no such runs, or a credential that may
                // not see them, never will show any: the checks stand as they
                // read without.
                Err(error)
                    if matches!(
                        error.kind,
                        ForgeErrorKind::Forbidden
                            | ForgeErrorKind::NotFound
                            | ForgeErrorKind::UnsupportedHostFeature
                    ) => {}
                Err(error) => {
                    tracing::debug!(%host, "workflow runs could not be read: {error}");
                    approvals_unread = true;
                }
            }
        }
        Ok((checks, approvals_unread))
    }

    /// `pull_request` and every check of its head commit by name, for a person
    /// reading them: kept for as long as checks stay fresh, however many
    /// Clients ask meanwhile, and no more asked of its host than that says.
    pub(crate) async fn pull_request_checks(
        &self,
        pull_request: &PullRequestRef,
        priority: Priority,
    ) -> Result<PullRequestChecks, ForgeError> {
        let key = pull_request
            .normalized()
            .ok_or_else(|| no_pull_request(pull_request))?;
        let forge = self.clone();
        let read = key.clone();
        self.inner
            .checks
            .get(
                key,
                |_| ttl::CHECKS,
                move || async move { forge.read_checks(&read, priority).await },
            )
            .await
            .map(Cached::into_value)
    }

    async fn read_checks(
        &self,
        pull_request: &PullRequestRef,
        priority: Priority,
    ) -> Result<PullRequestChecks, ForgeError> {
        let host = host_of(pull_request)?;
        let read = self
            .pull_request_field(
                pull_request,
                &format!("{PULL_REQUEST_FIELDS} {}", first_checks(&host)),
                None,
                priority,
            )
            .await?;
        let detail = detail_of(
            &read,
            &host,
            &pull_request.repository,
            self.inner.clock.now(),
        )?;
        let (checks, _) = self
            .every_check(&host, pull_request, &read, &detail, priority)
            .await?;
        Ok(PullRequestChecks { detail, checks })
    }

    /// The workflow runs of the commit `head_sha`, whose jobs GitHub adds to
    /// the checks only as each starts. Polled with every read of the checks,
    /// so revalidated, spending none of the quota where nothing changed; but
    /// read whole again past [`FRESHNESS_CEILING`], since what a run says may
    /// move with the host still answering that nothing did.
    async fn pull_request_runs(
        &self,
        host: &ForgeHost,
        pull_request: &PullRequestRef,
        head_sha: &str,
        priority: Priority,
    ) -> Result<Vec<Value>, ForgeError> {
        let request = ApiRequest::get(
            host.clone(),
            &format!(
                "/repos/{}/actions/runs?head_sha={head_sha}&per_page=100",
                pull_request.repository
            ),
        )
        .priority(priority);
        let answer = self.revalidated(request, FRESHNESS_CEILING).await?;
        let mut body: Value = answer.json()?;
        match body["workflow_runs"].take() {
            Value::Array(runs) => Ok(runs),
            _ => Ok(Vec::new()),
        }
    }

    /// Everything said on `pull_request`, but by whoever only approved
    /// silently: its comments — those of them updated since `since` at the
    /// least — its reviews, and every reply of every review's thread. `None`
    /// where it could not be read whole, so nothing is ever taken for told
    /// that was missed.
    pub(crate) async fn remarks(
        &self,
        pull_request: &PullRequestRef,
        since: crate::protocol::SessionTimestamp,
    ) -> Result<Option<Vec<Remark>>, ForgeError> {
        let comments = async {
            let mut remarks = Vec::new();
            let selection = format!(
                "comments(first: 100, after: $after, orderBy: {{field: UPDATED_AT, direction: \
                 DESC}}) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ {COMMENT_FIELDS} }} }}"
            );
            let whole = every_page(
                None,
                |cursor| self.connection(pull_request, "comments", &selection, cursor),
                |comments| {
                    remarks.extend(nodes(comments).filter_map(|node| comment_of(node, None)));
                    // Most recently updated first, so the rest are older
                    // still.
                    nodes(comments)
                        .last()
                        .and_then(|node| moment(node["updatedAt"].as_str()?))
                        .is_none_or(|updated| updated >= since)
                },
            )
            .await?;
            Ok::<_, ForgeError>(whole.then_some(remarks))
        };
        let reviews = async {
            let mut remarks = Vec::new();
            let selection = "reviews(first: 100, after: $after) { pageInfo { hasNextPage endCursor \
                             } nodes { id body state submittedAt lastEditedAt url isMinimized \
                             author { login } } }";
            let whole = every_page(
                None,
                |cursor| self.connection(pull_request, "reviews", selection, cursor),
                |reviews| {
                    remarks.extend(nodes(reviews).filter_map(review_of));
                    true
                },
            )
            .await?;
            Ok(whole.then_some(remarks))
        };
        let threads = self.thread_remarks(pull_request);
        let (comments, reviews, threads) = tokio::try_join!(comments, reviews, threads)?;
        Ok(comments
            .zip(reviews)
            .zip(threads)
            .map(|((comments, reviews), threads)| {
                let mut remarks = comments;
                remarks.extend(reviews);
                remarks.extend(threads);
                remarks.sort_by_key(|remark| remark.created_at);
                remarks
            }))
    }

    /// Every reply of every review's thread, each thread read to its end.
    async fn thread_remarks(
        &self,
        pull_request: &PullRequestRef,
    ) -> Result<Option<Vec<Remark>>, ForgeError> {
        let mut remarks = Vec::new();
        // Each thread longer than its first page: its id, where that page
        // ended, and the file it is on.
        let mut longer = Vec::new();
        let selection = format!(
            "reviewThreads(first: 50, after: $after) {{ pageInfo {{ hasNextPage endCursor }} \
             nodes {{ id path comments(first: 50) {{ pageInfo {{ hasNextPage endCursor }} nodes \
             {{ {COMMENT_FIELDS} }} }} }} }}"
        );
        let mut whole = every_page(
            None,
            |cursor| self.connection(pull_request, "reviewThreads", &selection, cursor),
            |threads| {
                for thread in nodes(threads) {
                    let path = string(thread, "path");
                    let replies = &thread["comments"];
                    remarks.extend(
                        nodes(replies).filter_map(|node| comment_of(node, path.as_deref())),
                    );
                    if let Some(next) = next_page(replies) {
                        longer.push((string(thread, "id").unwrap_or_default(), next, path));
                    }
                }
                true
            },
        )
        .await?;
        for (id, next, path) in longer {
            whole &= every_page(
                Some(next),
                |cursor| self.thread_replies(pull_request, &id, cursor),
                |replies| {
                    remarks.extend(
                        nodes(replies).filter_map(|node| comment_of(node, path.as_deref())),
                    );
                    true
                },
            )
            .await?;
        }
        Ok(whole.then_some(remarks))
    }

    /// The connection `name` of `pull_request`, which `selection` selects
    /// from `cursor` on.
    async fn connection(
        &self,
        pull_request: &PullRequestRef,
        name: &str,
        selection: &str,
        cursor: Option<String>,
    ) -> Result<Value, ForgeError> {
        let mut read = self
            .pull_request_field(
                pull_request,
                selection,
                cursor.as_deref(),
                Priority::Background,
            )
            .await?;
        Ok(read[name].take())
    }

    /// The replies of the thread `id` of `pull_request` from `cursor` on.
    async fn thread_replies(
        &self,
        pull_request: &PullRequestRef,
        id: &str,
        cursor: Option<String>,
    ) -> Result<Value, ForgeError> {
        let node = BatchNode::new(format!(
            "node(id: $thread) {{ ... on PullRequestReviewThread {{ comments(first: 100, after: \
             $after) {{ pageInfo {{ hasNextPage endCursor }} nodes {{ {COMMENT_FIELDS} }} }} }} }}"
        ))
        .variable("thread", "ID!", id)
        .variable("after", "String", cursor);
        let mut read = self
            .batched(
                &host_of(pull_request)?,
                Priority::Background,
                BatchPolicy::SUMMARY,
                node,
                None,
            )
            .await?;
        Ok(read["comments"].take())
    }
}

/// Reads a connection a page at a time from `cursor`, or its beginning, each
/// page as `read` reads it and handed to `take`, which says whether any
/// further is wanted. Answers whether it was read as far as it was wanted: not
/// where it was gone, or ran past [`MOST_PAGES`].
pub(crate) async fn every_page<P: Future<Output = Result<Value, ForgeError>>>(
    mut cursor: Option<String>,
    read: impl Fn(Option<String>) -> P,
    mut take: impl FnMut(&Value) -> bool,
) -> Result<bool, ForgeError> {
    for _ in 0..MOST_PAGES {
        let page = read(cursor).await?;
        if page.is_null() {
            return Ok(false);
        }
        let goes_on = take(&page);
        cursor = next_page(&page).filter(|_| goes_on);
        if cursor.is_none() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn fingerprint_of(read: &Value) -> Fingerprint {
    let counts = |connection: &Value| {
        let mut counts = connection
            .as_array()
            .into_iter()
            .flatten()
            .filter(|count| count["count"].as_u64().is_some_and(|count| count > 0))
            .map(|count| format!("{}:{}", count["state"], count["count"]))
            .collect::<Vec<_>>();
        counts.sort();
        counts.join(",")
    };
    let newest_edit = |connection: &Value| {
        nodes(connection)
            .filter_map(|node| string(node, "lastEditedAt"))
            .max()
            .unwrap_or_default()
    };
    let contexts = read
        .pointer("/commits/nodes/0/commit/statusCheckRollup/contexts")
        .unwrap_or(&Value::Null);
    Fingerprint {
        status: format!(
            "{} {} {} {} {} {} {}",
            read["state"],
            read["mergeable"],
            // Only whether it is behind its base is read of this; the rest
            // moves with the checks and reviews.
            read["mergeStateStatus"] == "BEHIND",
            read["headRefOid"],
            counts(&contexts["checkRunCountsByState"]),
            counts(&contexts["statusContextCountsByState"]),
            read["mergeQueueRemovals"]["filteredCount"],
        ),
        remarks: format!(
            "{} {} {} {} {}",
            read["comments"]["totalCount"],
            newest_edit(&read["comments"]),
            read["reviews"]["totalCount"],
            newest_edit(&read["reviews"]),
            read["reviewThreads"]["totalCount"],
        ),
    }
}

/// What a comment, on the pull request or on `path` in a review's thread,
/// says; none for one a maintainer hid, which the host collapses.
pub(crate) fn comment_of(node: &Value, path: Option<&str>) -> Option<Remark> {
    if node["isMinimized"].as_bool().unwrap_or_default() {
        return None;
    }
    Some(Remark {
        id: string(node, "id")?,
        author: node
            .pointer("/author/login")
            .and_then(Value::as_str)
            .map(str::to_owned),
        body: node["body"].as_str().unwrap_or_default().to_owned(),
        created_at: moment(node["createdAt"].as_str()?)?,
        edited_at: node["lastEditedAt"].as_str().and_then(moment),
        url: string(node, "url"),
        path: path.map(str::to_owned),
        review_state: None,
    })
}

/// What a review says; none for one not yet submitted, or hidden, or with no
/// word and no verdict of its own, which only holds what its threads say.
pub(crate) fn review_of(node: &Value) -> Option<Remark> {
    let state = string(node, "state");
    let verdict = matches!(
        state.as_deref(),
        Some("APPROVED" | "CHANGES_REQUESTED" | "DISMISSED")
    );
    let silent = node["body"]
        .as_str()
        .is_none_or(|body| body.trim().is_empty());
    if silent && !verdict {
        return None;
    }
    let mut review = node.clone();
    review["createdAt"] = node["submittedAt"].clone();
    let mut remark = comment_of(&review, None)?;
    remark.review_state = state;
    Some(remark)
}

/// A check as the host listed it, with what tells it from another of its
/// name.
struct ListedCheck {
    check: WatchedCheck,
    workflow: String,
    /// When it last moved, the latest there is for one still running.
    at: String,
}

/// The checks `contexts` list, once each: a host lists every run of one, and
/// where two are of one workflow and name the latest stands, or the one
/// still running.
fn checks_of(contexts: &[Value]) -> Vec<WatchedCheck> {
    // The latest run of each workflow a pull request began, of which an
    // earlier one's cancelled checks were superseded. Runs begun any other
    // way may be of different things on one commit, and supersede nothing.
    let mut newest = HashMap::<String, u64>::new();
    let lineage = |context: &Value| {
        let run = &context["checkSuite"]["workflowRun"];
        let event = run["event"].as_str()?;
        let number = run["runNumber"].as_u64()?;
        matches!(event, "pull_request" | "pull_request_target")
            .then(|| (format!("{} {event}", run["workflow"]["id"]), number))
    };
    for context in contexts {
        if let Some((lineage, number)) = lineage(context) {
            let name = string(context, "name").unwrap_or_default();
            for key in [format!("{lineage} {name}"), lineage] {
                let held = newest.entry(key).or_default();
                *held = number.max(*held);
            }
        }
    }
    let mut kept = Vec::<ListedCheck>::new();
    for context in contexts {
        let Some(name) = string(context, "name").or_else(|| string(context, "context")) else {
            continue;
        };
        let status = status_of(context);
        let required = context["isRequired"].as_bool().unwrap_or_default();
        if status == CheckStatus::Cancelled
            && let Some((lineage, number)) = lineage(context)
        {
            // A required check is named, so only a newer one of its name
            // stands in for it.
            let key = if required {
                format!("{lineage} {name}")
            } else {
                lineage
            };
            if newest.get(&key).is_some_and(|newest| number < *newest) {
                continue;
            }
        }
        let at = if status == CheckStatus::Pending {
            "9999".to_owned()
        } else {
            ["completedAt", "startedAt", "createdAt"]
                .into_iter()
                .find_map(|field| string(context, field))
                .unwrap_or_default()
        };
        let listed = ListedCheck {
            check: WatchedCheck {
                name,
                status,
                url: string(context, "detailsUrl").or_else(|| string(context, "targetUrl")),
                required,
                run: context["databaseId"].as_u64().map(|id| CheckRun {
                    id,
                    workflow_run: context
                        .pointer("/checkSuite/workflowRun/databaseId")
                        .and_then(Value::as_u64),
                }),
            },
            workflow: context
                .pointer("/checkSuite/workflowRun/workflow/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            at,
        };
        match kept
            .iter_mut()
            .find(|held| held.check.name == listed.check.name && held.workflow == listed.workflow)
        {
            Some(held) if listed.at >= held.at => *held = listed,
            Some(_) => {}
            None => kept.push(listed),
        }
    }
    let mut names = HashMap::<String, usize>::new();
    for listed in &kept {
        *names.entry(listed.check.name.clone()).or_default() += 1;
    }
    let mut checks = kept
        .into_iter()
        .map(|listed| {
            let mut check = listed.check;
            if names[&check.name] > 1 && !listed.workflow.is_empty() {
                check.name = format!("{} / {}", listed.workflow, check.name);
            }
            check
        })
        .collect::<Vec<_>>();
    checks.sort_by(|left, right| left.name.cmp(&right.name));
    checks
}

fn status_of(context: &Value) -> CheckStatus {
    if context["status"]
        .as_str()
        .is_some_and(|status| status != "COMPLETED" && !status.is_empty())
    {
        return CheckStatus::Pending;
    }
    match context["conclusion"]
        .as_str()
        .or_else(|| context["state"].as_str())
    {
        Some("SUCCESS") => CheckStatus::Success,
        Some("ACTION_REQUIRED") => CheckStatus::ActionRequired,
        Some("FAILURE" | "ERROR" | "TIMED_OUT" | "STARTUP_FAILURE") => CheckStatus::Failure,
        Some("CANCELLED") => CheckStatus::Cancelled,
        Some("SKIPPED") => CheckStatus::Skipped,
        Some("PENDING" | "EXPECTED") => CheckStatus::Pending,
        _ => CheckStatus::Neutral,
    }
}

/// Adds to `checks` each of `runs` — the workflow runs of one commit — that
/// waits for approval or has yet to finish and that no check listed is
/// already of, where it may be pull request `number`'s, from `head_branch`.
fn with_workflow_runs(
    checks: &mut Vec<WatchedCheck>,
    runs: &[Value],
    number: u64,
    head_branch: &str,
) {
    let of = |checks: &[WatchedCheck], statuses: &[CheckStatus]| {
        checks
            .iter()
            .filter(|check| statuses.contains(&check.status))
            .filter_map(|check| check.workflow_run()?.rsplit('/').next()?.parse().ok())
            .collect::<HashSet<u64>>()
    };
    let waiting = of(checks, &[CheckStatus::ActionRequired]);
    let running = of(checks, &[CheckStatus::ActionRequired, CheckStatus::Pending]);
    for run in runs {
        let Some(id) = run["id"].as_u64() else {
            continue;
        };
        // A run says which pull requests it is for, but not of a fork's.
        let another = run["pull_requests"].as_array().is_some_and(|named| {
            !named.is_empty()
                && !named
                    .iter()
                    .any(|one| one["number"].as_u64() == Some(number))
        });
        if another {
            continue;
        }
        let gated = run["conclusion"] == "action_required" || run["status"] == "action_required";
        let status = if gated {
            let event = run["event"].as_str().unwrap_or_default();
            if waiting.contains(&id)
                || !event.starts_with("pull_request")
                || run["head_branch"].as_str() != Some(head_branch)
            {
                continue;
            }
            CheckStatus::ActionRequired
        } else {
            let unfinished = matches!(
                run["status"].as_str(),
                Some("requested" | "queued" | "pending" | "waiting" | "in_progress")
            );
            if !unfinished || running.contains(&id) {
                continue;
            }
            CheckStatus::Pending
        };
        checks.push(WatchedCheck {
            name: string(run, "name").unwrap_or_else(|| format!("Workflow run {id}")),
            status,
            url: string(run, "html_url"),
            required: false,
            run: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn job(name: &str, status: &str, conclusion: Option<&str>, run: u64) -> Value {
        json!({
            "__typename": "CheckRun", "name": name, "status": status, "conclusion": conclusion,
            "startedAt": format!("2026-12-01T00:0{run}:00Z"),
            "completedAt": conclusion.map(|_| format!("2026-12-01T00:0{run}:30Z")),
            "detailsUrl": format!("https://github.com/o/r/actions/runs/{run}/job/{run}"),
            "isRequired": false,
            "checkSuite": { "workflowRun": {
                "event": "pull_request", "runNumber": run, "workflow": { "id": "W", "name": "CI" }
            } }
        })
    }

    fn stood(checks: &[WatchedCheck]) -> Vec<(&str, CheckStatus)> {
        checks
            .iter()
            .map(|check| (check.name.as_str(), check.status))
            .collect()
    }

    #[test]
    fn each_check_stands_once_as_its_latest_run_says() {
        let checks = checks_of(&[
            job("test", "COMPLETED", Some("FAILURE"), 1),
            job("test", "COMPLETED", Some("SUCCESS"), 2),
            job("lint", "IN_PROGRESS", None, 1),
            job("lint", "COMPLETED", Some("SUCCESS"), 2),
            json!({ "__typename": "StatusContext", "context": "deploy", "state": "PENDING",
                    "targetUrl": "https://ci.example/1", "isRequired": true }),
        ]);
        assert_eq!(
            stood(&checks),
            [
                ("deploy", CheckStatus::Pending),
                ("lint", CheckStatus::Pending),
                ("test", CheckStatus::Success)
            ]
        );
        assert!(checks[0].required);
        assert_eq!(checks[0].url.as_deref(), Some("https://ci.example/1"));
    }

    #[test]
    fn what_a_newer_run_cancelled_is_no_failure() {
        let checks = checks_of(&[
            job("matrix (${{ os }})", "COMPLETED", Some("CANCELLED"), 1),
            job("test", "COMPLETED", Some("SUCCESS"), 2),
        ]);
        assert_eq!(stood(&checks), [("test", CheckStatus::Success)]);
        // One a merge requires is gone only for one of its own name.
        let mut required = job("gate", "COMPLETED", Some("CANCELLED"), 1);
        required["isRequired"] = true.into();
        let checks = checks_of(&[required, job("test", "COMPLETED", Some("SUCCESS"), 2)]);
        assert_eq!(checks.len(), 2);
    }

    #[test]
    fn checks_of_one_name_from_two_workflows_are_told_apart() {
        let mut other = job("test", "COMPLETED", Some("FAILURE"), 2);
        other["checkSuite"]["workflowRun"]["workflow"] = json!({ "id": "N", "name": "Nightly" });
        let checks = checks_of(&[job("test", "COMPLETED", Some("SUCCESS"), 1), other]);
        assert_eq!(
            stood(&checks),
            [
                ("CI / test", CheckStatus::Success),
                ("Nightly / test", CheckStatus::Failure)
            ]
        );
    }

    #[test]
    fn a_run_waiting_for_approval_or_a_runner_is_a_check_until_its_jobs_are() {
        let run = |id: u64, status: &str, conclusion: Option<&str>| {
            json!({
                "id": id, "name": format!("run {id}"), "status": status, "conclusion": conclusion,
                "event": "pull_request", "head_branch": "fix", "pull_requests": [],
                "html_url": format!("https://github.com/o/r/actions/runs/{id}")
            })
        };
        let mut checks = checks_of(&[job("lint", "QUEUED", None, 3)]);
        let mut elsewhere = run(6, "queued", None);
        elsewhere["pull_requests"] = json!([{ "number": 8 }]);
        let mut branch = run(7, "completed", Some("action_required"));
        branch["head_branch"] = "other".into();
        with_workflow_runs(
            &mut checks,
            &[
                run(1, "completed", Some("success")),
                run(2, "queued", None),
                run(3, "in_progress", None),
                run(4, "completed", Some("action_required")),
                elsewhere,
                branch,
            ],
            7,
            "fix",
        );
        assert_eq!(
            stood(&checks),
            [
                ("lint", CheckStatus::Pending),
                ("run 2", CheckStatus::Pending),
                ("run 4", CheckStatus::ActionRequired)
            ]
        );
    }

    #[test]
    fn a_review_is_a_remark_where_it_says_or_decides_anything() {
        let review = |state: &str, body: &str, submitted: Option<&str>| {
            json!({ "id": "r", "state": state, "body": body, "submittedAt": submitted,
                    "author": { "login": "octo" } })
        };
        let at = Some("2026-12-01T00:00:00Z");
        assert!(review_of(&review("COMMENTED", " ", at)).is_none());
        assert!(review_of(&review("PENDING", "draft", None)).is_none());
        assert!(review_of(&review("COMMENTED", "Look", at)).is_some());
        let approved = review_of(&review("APPROVED", "", at)).unwrap();
        assert_eq!(approved.review_state.as_deref(), Some("APPROVED"));
        let mut hidden = review("COMMENTED", "spam", at);
        hidden["isMinimized"] = true.into();
        assert!(review_of(&hidden).is_none());
    }
}
