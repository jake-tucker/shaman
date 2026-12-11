//! Pull requests as a Forge Host reads them (ADR-0109): one by its number,
//! the latest whose head is a branch, and many at once — each a node of an
//! aliased GraphQL batch, so a page of them costs one request — and what a
//! person wrote of one, read into which it is.

use serde_json::Value;

use reqwest::Method;

use super::{
    ApiRequest, BatchNode, BatchPolicy, Cached, Forge, ForgeError, ForgeHost, Priority,
    cache::ttl,
    hygiene::{clean_block, refusal},
    is_repository_word,
};
use crate::protocol::{
    ForgeErrorKind, ForgeKind, PULL_REQUEST_CONTEXT_BODY_BYTES, PullRequestChecksState,
    PullRequestMergeability, PullRequestRef, PullRequestReviewDecision, PullRequestSnapshot,
    PullRequestState, SessionTimestamp,
};

/// What a pull request's every read selects of it.
pub(super) const PULL_REQUEST_FIELDS: &str = "number url title body state isDraft headRefName baseRefName \
     headRefOid additions deletions changedFiles updatedAt mergeable reviewDecision \
     isCrossRepository maintainerCanModify author { login } headRepository { nameWithOwner } \
     headRepositoryOwner { login } commits(last: 1) { nodes { commit { statusCheckRollup { \
     state } } } }";

/// How many of a branch's latest pull requests are read to find its own.
const BRANCH_CANDIDATES: u32 = 10;

/// Everything a read of a pull request learns of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestDetail {
    pub pull_request: PullRequestRef,
    pub url: String,
    pub head_sha: String,
    pub snapshot: PullRequestSnapshot,
    /// The repository its head is in, as `owner/name`, where it still is.
    pub head_repository: Option<String>,
    /// The login owning that repository, where it still stands.
    pub head_owner: Option<String>,
    pub is_cross_repository: bool,
    pub maintainer_can_modify: bool,
    /// Its description as anybody may be told it ([`clean_block`]), cut to
    /// [`PULL_REQUEST_CONTEXT_BODY_BYTES`].
    pub body: String,
    /// How many bytes the whole description runs to.
    pub body_bytes: usize,
}

/// `text`, an RFC 3339 moment as GitHub writes one, in milliseconds since
/// the Unix epoch.
pub(super) fn moment(text: &str) -> Option<SessionTimestamp> {
    let parsed =
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(parsed.unix_timestamp_nanos() / 1_000_000)
        .ok()
        .map(SessionTimestamp)
}

/// How a pull request whose GraphQL `state` is `value` stands.
pub(crate) fn pull_request_state(value: &Value) -> PullRequestState {
    match value.as_str() {
        Some("OPEN") => PullRequestState::Open,
        Some("CLOSED") => PullRequestState::Closed,
        Some("MERGED") => PullRequestState::Merged,
        _ => PullRequestState::Unknown,
    }
}

fn string(node: &Value, field: &str) -> Option<String> {
    node.get(field).and_then(Value::as_str).map(str::to_owned)
}

fn count(node: &Value, field: &str) -> u64 {
    node.get(field).and_then(Value::as_u64).unwrap_or_default()
}

/// A GraphQL `PullRequest` node, read on `host` of `repository`, as what
/// this Server keeps of it, read at `now`.
pub(crate) fn detail_of(
    node: &Value,
    host: &ForgeHost,
    repository: &str,
    now: SessionTimestamp,
) -> Result<PullRequestDetail, ForgeError> {
    let unreadable = || {
        ForgeError::new(
            ForgeErrorKind::UpstreamUnavailable,
            "the host's answer did not read as a pull request",
        )
    };
    let number = node
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(unreadable)?;
    let state = pull_request_state(&node["state"]);
    let checks_state = match node
        .pointer("/commits/nodes/0/commit/statusCheckRollup/state")
        .and_then(Value::as_str)
    {
        None => PullRequestChecksState::None,
        Some("SUCCESS") => PullRequestChecksState::Success,
        Some("FAILURE" | "ERROR") => PullRequestChecksState::Failure,
        Some("PENDING" | "EXPECTED") => PullRequestChecksState::Pending,
        Some(_) => PullRequestChecksState::Unknown,
    };
    let review_decision = match node.get("reviewDecision").and_then(Value::as_str) {
        None => PullRequestReviewDecision::None,
        Some("APPROVED") => PullRequestReviewDecision::Approved,
        Some("CHANGES_REQUESTED") => PullRequestReviewDecision::ChangesRequested,
        Some("REVIEW_REQUIRED") => PullRequestReviewDecision::ReviewRequired,
        Some(_) => PullRequestReviewDecision::Unknown,
    };
    let mergeability = match node.get("mergeable").and_then(Value::as_str) {
        Some("MERGEABLE") => PullRequestMergeability::Mergeable,
        Some("CONFLICTING") => PullRequestMergeability::Conflicting,
        Some("UNKNOWN") | None => PullRequestMergeability::Computing,
        Some(_) => PullRequestMergeability::Unknown,
    };
    // Cleaned before it is cut, since half a credential reads as none.
    let mut body = clean_block(&string(node, "body").unwrap_or_default());
    let body_bytes = body.len();
    body.truncate(body.floor_char_boundary(PULL_REQUEST_CONTEXT_BODY_BYTES));
    let snapshot = PullRequestSnapshot {
        state,
        is_draft: node
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        title: string(node, "title").unwrap_or_default(),
        head_branch: string(node, "headRefName").unwrap_or_default(),
        base_branch: string(node, "baseRefName").unwrap_or_default(),
        author: node
            .pointer("/author/login")
            .and_then(Value::as_str)
            .map(str::to_owned),
        checks_state,
        review_decision,
        mergeability,
        additions: count(node, "additions"),
        deletions: count(node, "deletions"),
        changed_files: count(node, "changedFiles"),
        updated_at: node
            .get("updatedAt")
            .and_then(Value::as_str)
            .and_then(moment)
            .unwrap_or(now),
        synced_at: now,
    };
    Ok(PullRequestDetail {
        pull_request: PullRequestRef {
            forge: ForgeKind::GitHub,
            host: host.as_str().to_owned(),
            repository: repository.to_ascii_lowercase(),
            number,
        },
        url: string(node, "url").unwrap_or_default(),
        head_sha: string(node, "headRefOid").unwrap_or_default(),
        snapshot,
        head_repository: node
            .pointer("/headRepository/nameWithOwner")
            .and_then(Value::as_str)
            .map(str::to_owned),
        head_owner: node
            .pointer("/headRepositoryOwner/login")
            .and_then(Value::as_str)
            .map(str::to_owned),
        is_cross_repository: node
            .get("isCrossRepository")
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        maintainer_can_modify: node
            .get("maintainerCanModify")
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        body,
        body_bytes,
    })
}

/// `owner/name` split in two, where it is.
pub(super) fn owner_and_name(repository: &str) -> Result<(&str, &str), ForgeError> {
    repository.split_once('/').ok_or_else(|| {
        ForgeError::new(
            ForgeErrorKind::NotFound,
            format!("{repository:?} names no repository as owner/name"),
        )
    })
}

/// The node reading pull request `number` of `repository`.
fn pull_request_node(repository: &str, number: u64) -> Result<BatchNode, ForgeError> {
    let (owner, name) = owner_and_name(repository)?;
    Ok(BatchNode::new(format!(
        "repository(owner: $owner, name: $name) {{ pullRequest(number: $number) {{ \
         {PULL_REQUEST_FIELDS} }} }}"
    ))
    .variable("owner", "String!", owner)
    .variable("name", "String!", name)
    .variable("number", "Int!", number))
}

/// How long a read of a pull request stays fresh: a minute while it is open,
/// ten once it is merged or closed.
fn fresh_for(detail: &PullRequestDetail) -> std::time::Duration {
    match detail.snapshot.state {
        PullRequestState::Open | PullRequestState::Unknown => ttl::OPEN_DETAIL,
        PullRequestState::Closed | PullRequestState::Merged => ttl::SETTLED,
    }
}

impl Forge {
    /// Pull request `pull_request`, read of its host now — joining a read of
    /// it under way, batched with others asked within `policy`'s window —
    /// or kept from a read still fresh, the last good answer standing in
    /// where the host is rate limited or silent.
    pub async fn pull_request(
        &self,
        pull_request: &PullRequestRef,
        priority: Priority,
        policy: BatchPolicy,
    ) -> Result<Cached<PullRequestDetail>, ForgeError> {
        let key = pull_request.normalized().ok_or_else(|| {
            ForgeError::new(
                ForgeErrorKind::NotFound,
                "the pull request is named by no host and repository",
            )
        })?;
        let host = ForgeHost::parse(&key.host).ok_or_else(|| {
            ForgeError::new(
                ForgeErrorKind::NotConfigured,
                "the pull request's host is none a name can reach",
            )
        })?;
        let forge = self.clone();
        let read = key.clone();
        self.inner
            .pull_requests
            .get(key, fresh_for, move || async move {
                forge
                    .read_pull_request(&host, &read, priority, policy)
                    .await
            })
            .await
    }

    /// Pull request `pull_request`, read of its host now, whatever was read
    /// of it before, and kept.
    pub async fn refresh_pull_request(
        &self,
        pull_request: &PullRequestRef,
        priority: Priority,
        policy: BatchPolicy,
    ) -> Result<Cached<PullRequestDetail>, ForgeError> {
        if let Some(key) = pull_request.normalized() {
            self.inner.pull_requests.invalidate(&key);
            self.inner.checks.invalidate(&key);
        }
        self.pull_request(pull_request, priority, policy).await
    }

    async fn read_pull_request(
        &self,
        host: &ForgeHost,
        pull_request: &PullRequestRef,
        priority: Priority,
        policy: BatchPolicy,
    ) -> Result<PullRequestDetail, ForgeError> {
        let node = pull_request_node(&pull_request.repository, pull_request.number)?;
        let answer = self.batched(host, priority, policy, node, None).await?;
        let read = answer.get("pullRequest").filter(|node| !node.is_null());
        let Some(read) = read else {
            return Err(ForgeError::new(
                ForgeErrorKind::NotFound,
                format!(
                    "{host} has no pull request #{} in {}",
                    pull_request.number, pull_request.repository
                ),
            ));
        };
        detail_of(read, host, &pull_request.repository, self.inner.clock.now())
    }

    /// The pull request whose head is `branch` of a repository `head_owner`
    /// owns, opened against `repository` on `host`: the latest open one, or
    /// else the latest merged or closed; none where there is none.
    pub async fn branch_pull_request(
        &self,
        host: &ForgeHost,
        repository: &str,
        branch: &str,
        head_owner: &str,
        priority: Priority,
    ) -> Result<Option<PullRequestDetail>, ForgeError> {
        let (owner, name) = owner_and_name(repository)?;
        let node = BatchNode::new(format!(
            "repository(owner: $owner, name: $name) {{ pullRequests(headRefName: $branch, \
             first: {BRANCH_CANDIDATES}, orderBy: {{field: UPDATED_AT, direction: DESC}}) {{ \
             nodes {{ {PULL_REQUEST_FIELDS} }} }} }}"
        ))
        .variable("owner", "String!", owner)
        .variable("name", "String!", name)
        .variable("branch", "String!", branch);
        let policy = match priority {
            Priority::Background => BatchPolicy::BACKGROUND,
            _ => BatchPolicy::INTERACTIVE,
        };
        let answer = self.batched(host, priority, policy, node, None).await?;
        let now = self.inner.clock.now();
        let candidates = answer
            .pointer("/pullRequests/nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter(|node| {
                node.pointer("/headRepositoryOwner/login")
                    .and_then(Value::as_str)
                    .is_some_and(|login| login.eq_ignore_ascii_case(head_owner))
            })
            .map(|node| detail_of(node, host, repository, now))
            .collect::<Result<Vec<_>, _>>()?;
        let open = candidates
            .iter()
            .find(|detail| detail.snapshot.state == PullRequestState::Open);
        Ok(open.or(candidates.first()).cloned())
    }

    /// Every pull request of `pull_requests`, read together — each a node of
    /// one aliased batch per host and token — answered in order, each with
    /// what it read or why it could not.
    pub async fn pull_request_statuses(
        &self,
        pull_requests: &[PullRequestRef],
        priority: Priority,
    ) -> Vec<Result<PullRequestDetail, ForgeError>> {
        futures_util::future::join_all(pull_requests.iter().map(|pull_request| async move {
            self.pull_request(pull_request, priority, BatchPolicy::SUMMARY)
                .await
                .map(Cached::into_value)
        }))
        .await
    }
}

impl Forge {
    /// The Forge Host and `owner/name` repository a Git remote's URL names,
    /// where it names one: an SSH alias read as this Server's Settings say.
    pub fn remote_target(&self, url: &str) -> Option<(ForgeHost, String)> {
        let settings = self.settings();
        let host = super::remote_forge_host(
            url,
            settings
                .hosts
                .iter()
                .map(|(host, config)| (host.as_str(), config)),
        )?;
        let repository = super::repository_path(url)?;
        Some((host, repository))
    }
}

/// A pull request to open in the repository it merges into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestToOpen {
    pub title: String,
    pub body: String,
    /// The branch it merges into.
    pub base_branch: String,
    /// The repository its commits are in, as `owner/name`, and their branch
    /// there.
    pub head_repository: String,
    pub head_branch: String,
    pub draft: bool,
}

/// What came of asking a Forge Host to open a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenedPullRequest {
    Opened(Box<PullRequestDetail>),
    /// The host would not, as it says.
    Refused(String),
}

impl Forge {
    /// Opens `asked` in `repository` on `host`, for whoever `priority` says
    /// waits on it. One renamed since its remote was is opened in by the name
    /// it goes by now: its host sends what is written to the old one away,
    /// having done nothing.
    pub async fn open_pull_request(
        &self,
        host: &ForgeHost,
        repository: &str,
        asked: &PullRequestToOpen,
        priority: Priority,
    ) -> Result<OpenedPullRequest, ForgeError> {
        let (owner, _) = owner_and_name(repository)?;
        let (head_owner, head_name) = owner_and_name(&asked.head_repository)?;
        let crosses = !asked.head_repository.eq_ignore_ascii_case(repository);
        let mut body = serde_json::json!({
            "title": asked.title,
            "body": asked.body,
            "base": asked.base_branch,
            "head": if crosses {
                format!("{head_owner}:{}", asked.head_branch)
            } else {
                asked.head_branch.clone()
            },
            "draft": asked.draft,
        });
        // The owner alone does not say which of its repositories is meant.
        if crosses && head_owner.eq_ignore_ascii_case(owner) {
            body["head_repo"] = Value::String(head_name.to_owned());
        }
        let open_in = |repository: &str| {
            self.call(
                ApiRequest::send(
                    host.clone(),
                    Method::POST,
                    &format!("/repos/{repository}/pulls"),
                    Some(body.clone()),
                )
                .priority(priority),
            )
        };
        let mut repository = repository.to_owned();
        let mut answer = open_in(&repository).await?;
        if (300..400).contains(&answer.status) {
            repository = self.goes_by(host, &repository, priority).await?;
            answer = open_in(&repository).await?;
        }
        let said: Value = answer.json()?;
        if !(200..300).contains(&answer.status) {
            return Ok(OpenedPullRequest::Refused(refusal_words(&said)));
        }
        let of = |pointer: &str| said.pointer(pointer).cloned().unwrap_or_default();
        // The same facts GraphQL gives of one, under the names it gives them.
        let node = serde_json::json!({
            "number": of("/number"),
            "url": of("/html_url"),
            "title": of("/title"),
            "body": of("/body"),
            "state": "OPEN",
            "isDraft": of("/draft"),
            "headRefName": of("/head/ref"),
            "baseRefName": of("/base/ref"),
            "headRefOid": of("/head/sha"),
            "additions": of("/additions"),
            "deletions": of("/deletions"),
            "changedFiles": of("/changed_files"),
            "updatedAt": of("/updated_at"),
            "isCrossRepository": crosses,
            "maintainerCanModify": of("/maintainer_can_modify"),
            "author": { "login": of("/user/login") },
            "headRepository": { "nameWithOwner": of("/head/repo/full_name") },
            "headRepositoryOwner": { "login": of("/head/repo/owner/login") },
        });
        detail_of(&node, host, &repository, answer.read_at)
            .map(|detail| OpenedPullRequest::Opened(Box::new(detail)))
    }
}

/// Why a host refused what was asked, as it answers one: its own message, and
/// that of each error beneath it, in words anybody may be told.
fn refusal_words(said: &Value) -> String {
    let words = said
        .pointer("/message")
        .into_iter()
        .chain(
            said.get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|error| error.get("message")),
        )
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(": ");
    if words.is_empty() {
        "it did not say why".to_owned()
    } else {
        refusal(&words)
    }
}

/// What a person wrote of a pull request, read into which it is: on which
/// host and repository where they said, and its number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestReference {
    /// The host its URL names.
    pub host: Option<String>,
    /// `owner/name`, where they said.
    pub repository: Option<String>,
    pub number: u64,
}

/// `text` read as a pull request: its URL, `#123`, `123`,
/// `owner/repo#123`, or `gh pr checkout` before any of them.
pub fn parse_pull_request_reference(text: &str) -> Option<PullRequestReference> {
    let mut text = text.trim();
    for prefix in ["gh pr checkout ", "gh pr view "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim();
        }
    }
    let number = |digits: &str| {
        digits
            .parse::<u64>()
            .ok()
            .filter(|number| *number > 0 && digits.bytes().all(|byte| byte.is_ascii_digit()))
    };
    if let Some((scheme, rest)) = text.split_once("://") {
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return None;
        }
        let rest = rest.split(['?', '#']).next()?;
        let mut parts = rest.split('/');
        let host = crate::protocol::forge_host_name(parts.next()?)?;
        let owner = parts.next().filter(|part| is_repository_word(part))?;
        let name = parts.next().filter(|part| is_repository_word(part))?;
        if parts.next()? != "pull" {
            return None;
        }
        return Some(PullRequestReference {
            host: Some(host),
            repository: Some(format!("{owner}/{name}")),
            number: number(parts.next()?)?,
        });
    }
    if let Some(digits) = text.strip_prefix('#') {
        return Some(PullRequestReference {
            host: None,
            repository: None,
            number: number(digits)?,
        });
    }
    if let Some((repository, digits)) = text.split_once('#') {
        let (owner, name) = repository.split_once('/')?;
        if !is_repository_word(owner) || !is_repository_word(name) {
            return None;
        }
        return Some(PullRequestReference {
            host: None,
            repository: Some(repository.to_owned()),
            number: number(digits)?,
        });
    }
    Some(PullRequestReference {
        host: None,
        repository: None,
        number: number(text)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_s_refusal_is_told_in_its_words_without_the_credential_in_them() {
        let refused = serde_json::json!({
            "message": "Validation Failed",
            "errors": [{ "message": "not with ghp_0123456789abcdefghijABCDEFGHIJ012345" }, {}],
        });
        assert_eq!(
            refusal_words(&refused),
            "Validation Failed: not with [credential withheld]"
        );
        assert_eq!(refusal_words(&Value::Null), "it did not say why");
    }

    #[test]
    fn a_pull_request_is_read_from_how_a_person_writes_it() {
        let read = |text: &str| parse_pull_request_reference(text);
        let unqualified = |number| PullRequestReference {
            host: None,
            repository: None,
            number,
        };
        assert_eq!(read("123"), Some(unqualified(123)));
        assert_eq!(read(" #45 "), Some(unqualified(45)));
        assert_eq!(read("gh pr checkout 9"), Some(unqualified(9)));
        assert_eq!(
            read("acme/widget#7"),
            Some(PullRequestReference {
                host: None,
                repository: Some("acme/widget".into()),
                number: 7
            })
        );
        assert_eq!(
            read("https://GitHub.com/acme/widget/pull/88/files?w=1"),
            Some(PullRequestReference {
                host: Some("github.com".into()),
                repository: Some("acme/widget".into()),
                number: 88
            })
        );
        assert_eq!(
            read("gh pr checkout https://ghe.example:8443/a/b/pull/3"),
            Some(PullRequestReference {
                host: Some("ghe.example:8443".into()),
                repository: Some("a/b".into()),
                number: 3
            })
        );
        for text in [
            "",
            "0",
            "#",
            "abc",
            "-3",
            "acme#3",
            "a/b/c#3",
            "https://github.com/acme/widget/issues/3",
            "ftp://github.com/a/b/pull/3",
            "https://github.com/acme/widget/pull/x",
        ] {
            assert_eq!(read(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_pull_request_node_reads_as_its_snapshot() {
        let node = serde_json::json!({
            "number": 7, "url": "https://github.com/Acme/Widget/pull/7", "title": "Fix it",
            "body": "Why", "state": "MERGED", "isDraft": false, "headRefName": "fix",
            "baseRefName": "main", "headRefOid": "abc", "additions": 3, "deletions": 1,
            "changedFiles": 2, "updatedAt": "2026-01-02T03:04:05Z", "mergeable": "UNKNOWN",
            "reviewDecision": "APPROVED", "isCrossRepository": true, "maintainerCanModify": true,
            "author": {"login": "octo"}, "headRepository": {"nameWithOwner": "forker/widget"},
            "headRepositoryOwner": {"login": "forker"},
            "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "FAILURE"}}}]}
        });
        let detail = detail_of(
            &node,
            &ForgeHost::github(),
            "Acme/Widget",
            SessionTimestamp(9),
        )
        .unwrap();
        assert_eq!(detail.pull_request.repository, "acme/widget");
        assert_eq!(detail.snapshot.state, PullRequestState::Merged);
        assert_eq!(
            detail.snapshot.checks_state,
            PullRequestChecksState::Failure
        );
        assert_eq!(
            detail.snapshot.review_decision,
            PullRequestReviewDecision::Approved
        );
        assert_eq!(
            detail.snapshot.mergeability,
            PullRequestMergeability::Computing
        );
        assert_eq!(
            detail.snapshot.updated_at,
            SessionTimestamp(1_767_323_045_000)
        );
        assert_eq!(detail.snapshot.synced_at, SessionTimestamp(9));
        assert_eq!(detail.head_repository.as_deref(), Some("forker/widget"));
        assert!(detail.is_cross_repository && detail.maintainer_can_modify);
        assert_eq!((detail.body.as_str(), detail.body_bytes), ("Why", 3));
        let mut long = node;
        long["body"] = "é".repeat(PULL_REQUEST_CONTEXT_BODY_BYTES).into();
        let cut = detail_of(&long, &ForgeHost::github(), "a/b", SessionTimestamp(9)).unwrap();
        assert_eq!(cut.body.len(), PULL_REQUEST_CONTEXT_BODY_BYTES);
        assert_eq!(cut.body_bytes, PULL_REQUEST_CONTEXT_BODY_BYTES * 2);
        // A token the cut falls within is none of it told.
        long["body"] = format!(
            "{}ghp_0123456789abcdefghijABCDEFGHIJ012345",
            "é ".repeat(PULL_REQUEST_CONTEXT_BODY_BYTES / 3 - 2)
        )
        .into();
        let cut = detail_of(&long, &ForgeHost::github(), "a/b", SessionTimestamp(9)).unwrap();
        assert!(cut.body.len() < cut.body_bytes && !cut.body.contains("ghp_"));
    }
}
