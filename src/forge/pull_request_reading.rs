//! One pull request read for an Agent (ADR-0112): how it stands, in little,
//! and each part of it asked for — its description, its checks, its review
//! threads and comments, its diff — and a repository's pull requests listed.
//!
//! What was said on one is told within [`CONVERSATION_BYTES`] at a time,
//! unresolved threads first and then comments, and a diff within
//! [`DIFF_BYTES`]: a cursor goes on from where an answer ended, of that part
//! alone. All of it is cleaned ([`super::hygiene`]) before it is counted, so
//! what is told and what is counted are the same.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    ApiRequest, BatchNode, BatchPolicy, Forge, ForgeError, ForgeHost, Priority,
    hygiene::{clean_block, clean_line, clean_url},
    is_repository_word,
    pr_watch::{
        CheckStatus, WatchedCheck,
        reads::{COMMENT_FIELDS, comment_of, every_page, host_of, nodes, review_of},
    },
    pull_requests::{PULL_REQUEST_FIELDS, detail_of},
};
use crate::protocol::{
    ForgeErrorKind, ListedPullRequest, PullRequestCheck, PullRequestCheckCounts,
    PullRequestListRequest, PullRequestListState, PullRequestListing, PullRequestReading,
    PullRequestRef, PullRequestRemark, PullRequestSection, PullRequestSnapshot, PullRequestState,
    PullRequestText, PullRequestThread, ReadPullRequestRequest,
};

/// The most of what was said on a pull request one answer tells.
pub(crate) const CONVERSATION_BYTES: usize = 32 * 1024;
/// The most of any one comment told, which its page has whole.
pub(crate) const REMARK_BYTES: usize = 8 * 1024;
/// The most of a diff one answer tells.
pub(crate) const DIFF_BYTES: usize = 48 * 1024;
/// The most of a description told.
pub(crate) const BODY_BYTES: usize = 32 * 1024;
/// What a remark costs beside its words: who wrote it, when and where.
const REMARK_OVERHEAD: usize = 160;
/// The most characters of a name or a title told.
pub(crate) const NAME_CHARS: usize = 300;
/// The longest a cursor runs.
const CURSOR_BYTES: usize = 1024;
/// How many pull requests a listing reads where its asker does not say, and
/// the most it reads.
const PAGE: u32 = 20;
const MOST_LISTED: u32 = 50;

/// Why a pull request was not read.
#[derive(Debug)]
pub(crate) enum ReadRefusal {
    /// What was asked cannot be read as asked: a cursor that is none, or
    /// whose place is gone.
    Invalid(String),
    Forge(ForgeError),
}

impl From<ForgeError> for ReadRefusal {
    fn from(error: ForgeError) -> Self {
        Self::Forge(error)
    }
}

/// Where a part goes on from.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Cursor {
    Conversation {
        threads: bool,
        comments: bool,
        resolved: bool,
        /// The part the last told stands in, and what names it there.
        phase: Phase,
        after: String,
    },
    Diff {
        head: String,
        at: usize,
    },
    List {
        /// What tells one search from another, so none goes on from another's
        /// place.
        search: String,
        after: String,
    },
}

/// What a conversation tells first, and then.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Unresolved,
    Resolved,
    Comments,
}

impl Cursor {
    fn spelled(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("a cursor always serializes"))
    }

    fn read(text: &str) -> Result<Self, ReadRefusal> {
        let cursor = (text.len() <= CURSOR_BYTES)
            .then(|| URL_SAFE_NO_PAD.decode(text.trim()).ok())
            .flatten()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        cursor.ok_or_else(|| {
            ReadRefusal::Invalid(
                "the cursor is none an earlier answer gave; leave it out to read from the start"
                    .to_owned(),
            )
        })
    }
}

fn gone() -> ReadRefusal {
    ReadRefusal::Invalid(
        "the pull request has moved since the cursor was given, so its place is gone; leave the \
         cursor out to read from the start"
            .to_owned(),
    )
}

/// `text` cleaned and cut to `bytes`.
pub(crate) fn told(text: &str, bytes: usize) -> PullRequestText {
    let text = clean_block(text);
    let end = text.floor_char_boundary(bytes);
    PullRequestText {
        truncated: end < text.len(),
        text: text[..end].to_owned(),
    }
}

/// `snapshot` with every name in it cleaned.
fn clean_snapshot(snapshot: &PullRequestSnapshot) -> PullRequestSnapshot {
    PullRequestSnapshot {
        title: clean_line(&snapshot.title, NAME_CHARS),
        head_branch: clean_line(&snapshot.head_branch, NAME_CHARS),
        base_branch: clean_line(&snapshot.base_branch, NAME_CHARS),
        author: snapshot
            .author
            .as_deref()
            .map(|author| clean_line(author, NAME_CHARS)),
        ..snapshot.clone()
    }
}

/// The repository `detail`'s pull request is in, as `owner/name`, by the name
/// its host gave it as it was read, which it may have been asked for by
/// another of.
pub(crate) fn held_in(detail: &super::PullRequestDetail) -> String {
    super::parse_pull_request_reference(&detail.url)
        .filter(|named| {
            named.number == detail.pull_request.number
                && named.host.as_deref() == Some(detail.pull_request.host.as_str())
        })
        .and_then(|named| named.repository)
        .unwrap_or_else(|| detail.pull_request.repository.clone())
        .to_ascii_lowercase()
}

/// How many of `checks` stand each way, `incomplete` where not all were read.
pub(crate) fn counted(checks: &[WatchedCheck], incomplete: bool) -> PullRequestCheckCounts {
    let of = |statuses: &[CheckStatus]| {
        checks
            .iter()
            .filter(|check| statuses.contains(&check.status))
            .count() as u64
    };
    PullRequestCheckCounts {
        passed: of(&[
            CheckStatus::Success,
            CheckStatus::Skipped,
            CheckStatus::Neutral,
        ]),
        pending: of(&[CheckStatus::Pending, CheckStatus::ActionRequired]),
        failed: of(&[CheckStatus::Failure, CheckStatus::Cancelled]),
        incomplete,
    }
}

/// The name `check` is told by, and asked for by.
pub(crate) fn check_name(check: &WatchedCheck) -> String {
    clean_line(&check.name, NAME_CHARS)
}

fn told_check(check: &WatchedCheck) -> PullRequestCheck {
    PullRequestCheck {
        name: check_name(check),
        url: check.url.as_deref().and_then(clean_url),
        ..check.clone().into()
    }
}

/// What `node`, a comment or a review, says; none for one hidden or silent.
fn told_remark(node: &Value, review: bool) -> Option<PullRequestRemark> {
    let remark = if review {
        review_of(node)
    } else {
        comment_of(node, None)
    }?;
    let body = told(&remark.body, REMARK_BYTES);
    Some(PullRequestRemark {
        id: clean_line(&remark.id, NAME_CHARS),
        author: remark
            .author
            .as_deref()
            .map(|author| clean_line(author, NAME_CHARS)),
        body: body.text,
        truncated: body.truncated,
        created_at: remark.created_at,
        url: remark.url.as_deref().and_then(clean_url),
        review_state: remark
            .review_state
            .map(|state| clean_line(&state, NAME_CHARS).to_lowercase()),
    })
}

fn told_thread(node: &Value) -> Option<PullRequestThread> {
    let replies = &node["comments"];
    Some(PullRequestThread {
        id: node["id"].as_str()?.to_owned(),
        path: node["path"]
            .as_str()
            .map(|path| clean_line(path, NAME_CHARS)),
        line: node["line"].as_u64(),
        resolved: node["isResolved"].as_bool().unwrap_or_default(),
        outdated: node["isOutdated"].as_bool().unwrap_or_default(),
        comments: nodes(replies)
            .filter_map(|reply| told_remark(reply, false))
            .collect(),
        truncated: replies["pageInfo"]["hasNextPage"]
            .as_bool()
            .unwrap_or_default(),
    })
}

/// One thing a conversation tells, in the order it tells them.
#[derive(Clone, Debug)]
enum Said {
    Thread(PullRequestThread),
    Comment(PullRequestRemark),
}

impl Said {
    fn id(&self) -> &str {
        match self {
            Self::Thread(thread) => &thread.id,
            Self::Comment(remark) => &remark.id,
        }
    }

    fn bytes(&self) -> usize {
        let of = |remark: &PullRequestRemark| remark.body.len() + REMARK_OVERHEAD;
        match self {
            Self::Thread(thread) => REMARK_OVERHEAD + thread.comments.iter().map(of).sum::<usize>(),
            Self::Comment(remark) => of(remark),
        }
    }
}

/// A part of a conversation, and what reads on from it.
struct Page {
    said: Vec<Said>,
    cursor: Option<String>,
}

/// What of `threads`, as their host orders them, and then of `comments` is
/// told after `from`, within [`CONVERSATION_BYTES`], but always something.
fn page(
    threads: Option<Vec<PullRequestThread>>,
    comments: Option<Vec<PullRequestRemark>>,
    resolved: bool,
    from: Option<(Phase, &str)>,
) -> Result<Page, ReadRefusal> {
    let asked = (threads.is_some(), comments.is_some());
    let threads = threads.unwrap_or_default();
    let mut phases = vec![(
        Phase::Unresolved,
        threads
            .iter()
            .cloned()
            .map(Said::Thread)
            .collect::<Vec<_>>(),
    )];
    if resolved {
        phases.push((
            Phase::Resolved,
            threads.into_iter().map(Said::Thread).collect(),
        ));
    }
    phases.push((
        Phase::Comments,
        comments
            .unwrap_or_default()
            .into_iter()
            .map(Said::Comment)
            .collect(),
    ));
    let mut remaining = Vec::new();
    for (phase, all) in phases {
        let after = match from {
            Some((at, _)) if phase < at => continue,
            // A thread resolved since still holds its place among them all.
            Some((at, id)) if phase == at => {
                all.iter()
                    .position(|said| said.id() == id)
                    .ok_or_else(gone)?
                    + 1
            }
            _ => 0,
        };
        remaining.extend(
            all.into_iter()
                .skip(after)
                .filter(|said| match (phase, said) {
                    (Phase::Unresolved, Said::Thread(thread)) => !thread.resolved,
                    (Phase::Resolved, Said::Thread(thread)) => thread.resolved,
                    _ => true,
                })
                .map(|said| (phase, said)),
        );
    }
    let mut spent = 0;
    let mut fits = 0;
    for (_, said) in &remaining {
        spent += said.bytes();
        if fits > 0 && spent > CONVERSATION_BYTES {
            break;
        }
        fits += 1;
    }
    let cursor = (fits < remaining.len()).then(|| {
        let (phase, last) = &remaining[fits - 1];
        Cursor::Conversation {
            threads: asked.0,
            comments: asked.1,
            resolved,
            phase: *phase,
            after: last.id().to_owned(),
        }
        .spelled()
    });
    Ok(Page {
        said: remaining
            .into_iter()
            .take(fits)
            .map(|(_, said)| said)
            .collect(),
        cursor,
    })
}

impl Forge {
    /// `pull_request` as `request` asks for it, read now.
    pub(crate) async fn read_whole(
        &self,
        pull_request: &PullRequestRef,
        request: &ReadPullRequestRequest,
        priority: Priority,
    ) -> Result<PullRequestReading, ReadRefusal> {
        if let Some(cursor) = &request.cursor {
            return self
                .read_on(pull_request, Cursor::read(cursor)?, priority)
                .await;
        }
        let asks = |section| request.include.contains(&section);
        let (read, raw) = self
            .looked_at(
                pull_request,
                "autoMergeRequest { enabledAt } counted: reviewThreads(first: 100) { pageInfo { \
                 hasNextPage } nodes { isResolved } }",
                priority,
            )
            .await?;
        let detail = &read.detail;
        let threads = &raw["counted"];
        let behind_by = async {
            if detail.snapshot.state != PullRequestState::Open {
                return None;
            }
            self.behind_by(pull_request, detail, priority).await
        };
        let conversation = async {
            if !asks(PullRequestSection::Threads) && !asks(PullRequestSection::Comments) {
                return Ok(None);
            }
            self.conversation(
                pull_request,
                asks(PullRequestSection::Threads),
                asks(PullRequestSection::Comments),
                request.include_resolved,
                None,
                priority,
            )
            .await
            .map(Some)
        };
        let diff = async {
            if !asks(PullRequestSection::Diff) {
                return Ok(None);
            }
            self.diff(detail, 0, priority).await.map(Some)
        };
        let (behind_by, conversation, diff) = tokio::join!(behind_by, conversation, diff);
        let mut reading = PullRequestReading {
            behind_by,
            auto_merge_enabled: !raw["autoMergeRequest"].is_null(),
            checks: counted(&read.watched.checks, read.watched.approvals_unread),
            unresolved_threads: nodes(threads)
                .filter(|thread| thread["isResolved"].as_bool() == Some(false))
                .count() as u64,
            unresolved_threads_truncated: threads["pageInfo"]["hasNextPage"]
                .as_bool()
                .unwrap_or_default(),
            body: asks(PullRequestSection::Body)
                .then(|| told(raw["body"].as_str().unwrap_or_default(), BODY_BYTES)),
            check_runs: asks(PullRequestSection::Checks)
                .then(|| read.watched.checks.iter().map(told_check).collect()),
            ..unread(detail)
        };
        if let Some(page) = conversation? {
            with_page(
                &mut reading,
                page,
                asks(PullRequestSection::Threads),
                asks(PullRequestSection::Comments),
            );
        }
        if let Some((diff, cursor)) = diff? {
            reading.diff = Some(diff);
            reading.diff_cursor = cursor;
        }
        Ok(reading)
    }

    /// What follows `cursor` of `pull_request`, and nothing else of it.
    async fn read_on(
        &self,
        pull_request: &PullRequestRef,
        cursor: Cursor,
        priority: Priority,
    ) -> Result<PullRequestReading, ReadRefusal> {
        let detail = self
            .refresh_pull_request(pull_request, priority, BatchPolicy::SUMMARY)
            .await?
            .into_value();
        let mut reading = unread(&detail);
        match cursor {
            Cursor::Conversation {
                threads,
                comments,
                resolved,
                phase,
                after,
            } => {
                let page = self
                    .conversation(
                        pull_request,
                        threads,
                        comments,
                        resolved,
                        Some((phase, &after)),
                        priority,
                    )
                    .await?;
                with_page(&mut reading, page, threads, comments);
            }
            Cursor::Diff { head, at } => {
                if head != detail.head_sha {
                    return Err(gone());
                }
                let (diff, cursor) = self.diff(&detail, at, priority).await?;
                reading.diff = Some(diff);
                reading.diff_cursor = cursor;
            }
            Cursor::List { .. } => {
                return Err(ReadRefusal::Invalid(
                    "the cursor goes on with a listing of pull requests, not with one of them"
                        .to_owned(),
                ));
            }
        }
        Ok(reading)
    }

    /// How many commits the base of `pull_request` has that its head does
    /// not, where its host says.
    async fn behind_by(
        &self,
        pull_request: &PullRequestRef,
        detail: &super::PullRequestDetail,
        priority: Priority,
    ) -> Option<u64> {
        let (owner, name) = pull_request.repository.split_once('/')?;
        let head = if detail.is_cross_repository {
            format!(
                "{}:{}",
                detail.head_owner.as_deref()?,
                detail.snapshot.head_branch
            )
        } else {
            detail.snapshot.head_branch.clone()
        };
        let node = BatchNode::new(
            "repository(owner: $owner, name: $name) { pullRequest(number: $number) { baseRef { \
             compare(headRef: $head) { behindBy } } } }",
        )
        .variable("owner", "String!", owner)
        .variable("name", "String!", name)
        .variable("number", "Int!", pull_request.number)
        .variable("head", "String!", head);
        self.batched(
            &host_of(pull_request).ok()?,
            priority,
            BatchPolicy::SUMMARY,
            node,
            None,
        )
        .await
        .ok()?
        .pointer("/pullRequest/baseRef/compare/behindBy")
        .and_then(Value::as_u64)
    }

    async fn conversation(
        &self,
        pull_request: &PullRequestRef,
        threads: bool,
        comments: bool,
        resolved: bool,
        from: Option<(Phase, &str)>,
        priority: Priority,
    ) -> Result<Page, ReadRefusal> {
        let threads = async {
            if !threads {
                return Ok::<_, ForgeError>(None);
            }
            let mut all = Vec::new();
            let selection = format!(
                "reviewThreads(first: 50, after: $after) {{ pageInfo {{ hasNextPage endCursor }} \
                 nodes {{ id isResolved isOutdated path line comments(first: 50) {{ pageInfo {{ \
                 hasNextPage endCursor }} nodes {{ {COMMENT_FIELDS} }} }} }} }}"
            );
            self.every(
                "reviewThreads",
                pull_request,
                &selection,
                priority,
                |page| {
                    all.extend(nodes(page).filter_map(told_thread));
                },
            )
            .await?;
            Ok(Some(all))
        };
        let comments = async {
            if !comments {
                return Ok::<_, ForgeError>(None);
            }
            let mut said = Vec::new();
            let selection = format!(
                "comments(first: 100, after: $after) {{ pageInfo {{ hasNextPage endCursor }} \
                 nodes {{ {COMMENT_FIELDS} }} }}"
            );
            self.every("comments", pull_request, &selection, priority, |page| {
                said.extend(nodes(page).filter_map(|node| told_remark(node, false)));
            })
            .await?;
            let selection = "reviews(first: 100, after: $after) { pageInfo { hasNextPage \
                             endCursor } nodes { id body state submittedAt lastEditedAt url \
                             isMinimized author { login } } }";
            self.every("reviews", pull_request, selection, priority, |page| {
                said.extend(nodes(page).filter_map(|node| told_remark(node, true)));
            })
            .await?;
            said.sort_by(|left, right| {
                (left.created_at, &left.id).cmp(&(right.created_at, &right.id))
            });
            Ok(Some(said))
        };
        let (threads, comments) = tokio::try_join!(threads, comments)?;
        page(threads, comments, resolved, from)
    }

    /// Hands `take` each page of the connection `name` of `pull_request`
    /// `selection` selects.
    async fn every(
        &self,
        name: &str,
        pull_request: &PullRequestRef,
        selection: &str,
        priority: Priority,
        mut take: impl FnMut(&Value),
    ) -> Result<(), ForgeError> {
        let whole = every_page(
            None,
            |cursor| async move {
                let mut read = self
                    .pull_request_field(pull_request, selection, cursor.as_deref(), priority)
                    .await?;
                Ok(read[name].take())
            },
            |page| {
                take(page);
                true
            },
        )
        .await?;
        if !whole {
            tracing::debug!(name, "not all that was said on a pull request was read");
        }
        Ok(())
    }

    /// The diff of `detail`'s pull request from `at` on, and
    /// what reads the rest of it: what changed, file by file, where its host
    /// finds the diff too large to give.
    async fn diff(
        &self,
        detail: &super::PullRequestDetail,
        at: usize,
        priority: Priority,
    ) -> Result<(PullRequestText, Option<String>), ReadRefusal> {
        let host = host_of(&detail.pull_request)?;
        let path = format!(
            "/repos/{}/pulls/{}",
            held_in(detail),
            detail.pull_request.number
        );
        let asked = ApiRequest::get(host.clone(), &path)
            .priority(priority)
            .long()
            .as_diff();
        let answer = self.call(asked).await;
        let diff = match answer {
            // Megabytes, perhaps: apart from whatever else this thread runs.
            Ok(answer) if answer.status == 200 => tokio::task::spawn_blocking(move || {
                clean_block(&String::from_utf8_lossy(&answer.body))
            })
            .await
            .unwrap_or_default(),
            // 406 is GitHub's own refusal of one too large.
            Ok(answer) if answer.status != 406 => {
                return Err(ForgeError::new(
                    ForgeErrorKind::UpstreamUnavailable,
                    format!("{host} answered the diff with status {}", answer.status),
                )
                .into());
            }
            Err(error) if error.kind != ForgeErrorKind::UpstreamUnavailable => {
                return Err(error.into());
            }
            _ => self.changed_files(&host, &path, priority).await?,
        };
        if at > diff.len() || !diff.is_char_boundary(at) {
            return Err(gone());
        }
        let rest = &diff[at..];
        let mut end = rest.floor_char_boundary(DIFF_BYTES);
        if end < rest.len()
            && let Some(line) = rest[..end].rfind('\n').filter(|line| *line > 0)
        {
            end = line + 1;
        }
        let truncated = end < rest.len();
        let cursor = truncated.then(|| {
            Cursor::Diff {
                head: detail.head_sha.clone(),
                at: at + end,
            }
            .spelled()
        });
        Ok((
            PullRequestText {
                text: rest[..end].to_owned(),
                truncated,
            },
            cursor,
        ))
    }

    async fn changed_files(
        &self,
        host: &ForgeHost,
        path: &str,
        priority: Priority,
    ) -> Result<String, ForgeError> {
        let answer = self
            .call(
                ApiRequest::get(host.clone(), &format!("{path}/files?per_page=100"))
                    .priority(priority)
                    .long(),
            )
            .await?;
        let files: Value = answer.json()?;
        let listed = files
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| {
                format!(
                    "{} {} (+{} -{})",
                    clean_line(file["status"].as_str().unwrap_or("changed"), NAME_CHARS),
                    clean_line(file["filename"].as_str().unwrap_or_default(), NAME_CHARS),
                    file["additions"].as_u64().unwrap_or_default(),
                    file["deletions"].as_u64().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        let more = if answer.next_page.is_some() {
            "\n(and more files than these)"
        } else {
            ""
        };
        Ok(format!(
            "The diff is too large to read here. Files changed:\n{}{more}",
            listed.join("\n")
        ))
    }

    /// The pull requests of `repository` on `host` that `request` asks for,
    /// those most lately changed first.
    pub(crate) async fn list_pull_requests(
        &self,
        host: &ForgeHost,
        repository: &str,
        request: &PullRequestListRequest,
        priority: Priority,
    ) -> Result<PullRequestListing, ReadRefusal> {
        let query = list_query(repository, request);
        let search = blake3::hash(format!("{host} {query}").as_bytes()).to_hex()[..16].to_owned();
        let after = match &request.cursor {
            None => None,
            Some(cursor) => match Cursor::read(cursor)? {
                Cursor::List {
                    search: asked,
                    after,
                } if asked == search => Some(after),
                _ => {
                    return Err(ReadRefusal::Invalid(
                        "the cursor goes on with another listing than this; leave it out to list \
                         from the start"
                            .to_owned(),
                    ));
                }
            },
        };
        let first = request.page_size.unwrap_or(PAGE).clamp(1, MOST_LISTED);
        let data = self
            .graphql(
                ApiRequest::graphql(
                    host.clone(),
                    &format!(
                        "query PullRequestSearch($query: String!, $first: Int!, $after: String) \
                         {{ search(type: ISSUE, query: $query, first: $first, after: $after) {{ \
                         pageInfo {{ hasNextPage endCursor }} nodes {{ __typename \
                         ... on PullRequest {{ {PULL_REQUEST_FIELDS} repository {{ nameWithOwner \
                         }} }} }} }} }}"
                    ),
                    serde_json::json!({ "query": query, "first": first, "after": after }),
                )
                .priority(priority),
            )
            .await?;
        let found = &data["search"];
        let now = self.inner.clock.now();
        let pull_requests = nodes(found)
            .filter_map(|node| {
                let holder = node["repository"]["nameWithOwner"]
                    .as_str()
                    .unwrap_or(repository);
                let detail = detail_of(node, host, holder, now).ok()?;
                Some(ListedPullRequest {
                    url: detail.pull_request.page(),
                    snapshot: clean_snapshot(&detail.snapshot),
                    pull_request: detail.pull_request,
                })
            })
            .collect();
        Ok(PullRequestListing {
            host: host.as_str().to_owned(),
            repository: repository.to_owned(),
            pull_requests,
            next_cursor: super::pr_watch::reads::next_page(found)
                .map(|after| Cursor::List { search, after }.spelled()),
        })
    }
}

/// `detail` with nothing more of its pull request read.
fn unread(detail: &super::PullRequestDetail) -> PullRequestReading {
    PullRequestReading {
        pull_request: detail.pull_request.clone(),
        url: detail.pull_request.page(),
        head_sha: detail.head_sha.clone(),
        snapshot: clean_snapshot(&detail.snapshot),
        behind_by: None,
        auto_merge_enabled: false,
        checks: PullRequestCheckCounts::default(),
        unresolved_threads: 0,
        unresolved_threads_truncated: false,
        body: None,
        check_runs: None,
        threads: None,
        comments: None,
        conversation_cursor: None,
        diff: None,
        diff_cursor: None,
    }
}

fn with_page(reading: &mut PullRequestReading, page: Page, threads: bool, comments: bool) {
    let mut told = (Vec::new(), Vec::new());
    for said in page.said {
        match said {
            Said::Thread(thread) => told.0.push(thread),
            Said::Comment(comment) => told.1.push(comment),
        }
    }
    reading.threads = threads.then_some(told.0);
    reading.comments = comments.then_some(told.1);
    reading.conversation_cursor = page.cursor;
}

/// `value` as a quoted search term: GitHub's search has no escape for a
/// double quote, so one is let go.
fn quoted(value: &str) -> String {
    format!("\"{}\"", value.trim().replace('"', ""))
}

/// The search finding the pull requests `request` asks for in `repository`:
/// every word its asker gave quoted, so none is read as a qualifier.
fn list_query(repository: &str, request: &PullRequestListRequest) -> String {
    let mut terms = vec!["is:pr".to_owned()];
    if repository
        .split_once('/')
        .is_some_and(|(owner, name)| is_repository_word(owner) && is_repository_word(name))
    {
        terms.push(format!("repo:{repository}"));
    } else {
        // A search with no repository would range over all of GitHub.
        terms.push("repo:invalid/invalid".to_owned());
    }
    terms.extend(
        match request.state {
            PullRequestListState::Open => &["is:open"][..],
            PullRequestListState::Closed => &["is:closed", "is:unmerged"],
            PullRequestListState::Merged => &["is:merged"],
            PullRequestListState::All | PullRequestListState::Unknown => &[],
        }
        .iter()
        .map(|term| (*term).to_owned()),
    );
    let given = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    if let Some(author) = given(&request.author) {
        let author = author.trim();
        terms.push(if author == "@me" {
            "author:@me".to_owned()
        } else {
            format!("author:{}", quoted(author))
        });
    }
    for (qualifier, value) in [("head", &request.head), ("base", &request.base)] {
        if let Some(value) = given(value) {
            terms.push(format!("{qualifier}:{}", quoted(&value)));
        }
    }
    terms.extend(
        request
            .labels
            .iter()
            .filter(|label| !label.trim().is_empty())
            .map(|label| format!("label:{}", quoted(label))),
    );
    terms.push("sort:updated-desc".to_owned());
    terms.extend(
        request
            .text
            .split_whitespace()
            .map(quoted)
            .filter(|word| word.len() > 2),
    );
    terms.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SessionTimestamp;

    fn remark(id: &str, bytes: usize) -> PullRequestRemark {
        PullRequestRemark {
            id: id.into(),
            author: Some("octo".into()),
            body: "x".repeat(bytes),
            truncated: false,
            created_at: SessionTimestamp(1),
            url: None,
            review_state: None,
        }
    }

    fn thread(id: &str, resolved: bool, bytes: usize) -> PullRequestThread {
        PullRequestThread {
            id: id.into(),
            path: None,
            line: None,
            resolved,
            outdated: false,
            comments: vec![remark(&format!("{id}-1"), bytes)],
            truncated: false,
        }
    }

    fn ids(page: &Page) -> Vec<&str> {
        page.said.iter().map(Said::id).collect()
    }

    fn place(cursor: &str) -> (Phase, String) {
        match Cursor::read(cursor).unwrap() {
            Cursor::Conversation { phase, after, .. } => (phase, after),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_conversation_is_told_unresolved_threads_first_and_within_its_budget() {
        let threads = vec![
            thread("t1", true, 10),
            thread("t2", false, 20 * 1024),
            thread("t3", false, 20 * 1024),
        ];
        let comments = vec![remark("c1", 10), remark("c2", 10)];
        let read = |resolved, from: Option<(Phase, &str)>| {
            page(
                Some(threads.clone()),
                Some(comments.clone()),
                resolved,
                from,
            )
            .unwrap()
        };
        let first = read(false, None);
        assert_eq!(ids(&first), ["t2"], "the next would pass the budget");
        let (phase, after) = place(first.cursor.as_deref().unwrap());
        let second = read(false, Some((phase, &after)));
        assert_eq!(ids(&second), ["t3", "c1", "c2"]);
        assert!(second.cursor.is_none());
        let all = read(true, Some((Phase::Unresolved, "t2")));
        assert_eq!(ids(&all), ["t3", "t1", "c1", "c2"]);
        // A thread resolved since the cursor was given keeps its place.
        assert_eq!(
            ids(&read(false, Some((Phase::Unresolved, "t1")))),
            ["t2"],
            "goes on after t1, which is resolved"
        );
        assert!(matches!(
            page(
                Some(threads),
                None,
                false,
                Some((Phase::Unresolved, "gone"))
            ),
            Err(ReadRefusal::Invalid(_))
        ));
        // One past the budget by itself is told all the same.
        let long = page(None, Some(vec![remark("c", 99 * 1024)]), false, None).unwrap();
        assert_eq!(ids(&long), ["c"]);
    }

    #[test]
    fn a_cursor_is_read_only_as_it_was_given() {
        let cursor = Cursor::Diff {
            head: "abc".into(),
            at: 7,
        };
        assert_eq!(Cursor::read(&cursor.spelled()).unwrap(), cursor);
        for none in ["", "%%%", "e30", &"a".repeat(CURSOR_BYTES + 4)] {
            assert!(Cursor::read(none).is_err(), "{none:.20}");
        }
    }

    #[test]
    fn nothing_asked_of_a_listing_is_read_as_the_hosts_own_syntax() {
        let request = PullRequestListRequest {
            text: "fix repo:other/x \"is:closed".into(),
            author: Some("octo repo:other/x".into()),
            labels: vec!["good first \"issue".into()],
            head: Some("fix".into()),
            ..PullRequestListRequest::default()
        };
        assert_eq!(
            list_query("acme/widget", &request),
            "is:pr repo:acme/widget is:open author:\"octo repo:other/x\" head:\"fix\" \
             label:\"good first issue\" sort:updated-desc \"fix\" \"repo:other/x\" \"is:closed\""
        );
        assert!(list_query("not a repository", &request).contains("repo:invalid/invalid"));
    }
}
