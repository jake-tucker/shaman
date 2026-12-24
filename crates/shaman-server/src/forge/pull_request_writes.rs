//! What an Agent changes of a pull request (ADR-0112): opening one, changing
//! what it says, replying on it, reviewing it, and merging it.
//!
//! Each is made of a pull request just read ([`Forge::pull_request_to_write`])
//! with the one credential that read it, and names it by the repository it is
//! in now, as its host says, so that whoever decides whether it may be
//! changed decides it of the very thing that is. A host that answers a change
//! with anything but that it made it is a refusal in its own words; one that
//! does not answer may have made it all the same, which is told apart
//! ([`WriteRefusal::Unknown`]).

use reqwest::Method;
use serde_json::{Map, Value, json};

use super::{
    ApiAnswer, ApiRequest, BatchNode, BatchPolicy, Forge, ForgeCredential, ForgeError, ForgeHost,
    Priority, hygiene::clean_line, pr_watch::reads::host_of, pull_requests::pull_request_state,
};
use crate::protocol::{ForgeErrorKind, ForgeKind, PullRequestRef, PullRequestState};

/// How many hundreds of a repository's branch protection rules are read.
const MOST_RULE_PAGES: usize = 5;
/// The most of a host's own words a refusal repeats.
const SAID_CHARS: usize = 500;

/// Why a change was not made.
#[derive(Debug)]
pub(crate) enum WriteRefusal {
    /// The host could not be asked, or refused whoever asks.
    Forge(ForgeError),
    /// The change is refused, for what this says: nothing was changed.
    Refused(String),
    /// The host was asked and did not answer, so it may have been made.
    Unknown(ForgeError),
}

impl From<ForgeError> for WriteRefusal {
    fn from(error: ForgeError) -> Self {
        Self::Forge(error)
    }
}

/// What guards a branch against being pushed to directly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BranchGuard {
    None,
    /// It is its repository's default branch.
    Default,
    /// Its host says it is protected.
    Protected,
}

/// How a pull request is merged.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

impl MergeMethod {
    pub(crate) const ALL: [Self; 3] = [Self::Merge, Self::Squash, Self::Rebase];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }

    fn of(value: &Value) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|method| value.as_str() == Some(method.name().to_ascii_uppercase().as_str()))
    }
}

/// An open, closed or merged pull request as it stands just before it is
/// changed, and what it is to be changed with.
#[derive(Clone, Debug)]
pub(crate) struct Writing {
    /// Which it is, by the repository its host says it is in now.
    pub(crate) pull_request: PullRequestRef,
    pub(crate) head_sha: String,
    pub(crate) state: PullRequestState,
    pub(crate) is_draft: bool,
    host: ForgeHost,
    node_id: String,
    allowed: Vec<MergeMethod>,
    default_method: Option<MergeMethod>,
    credential: ForgeCredential,
    priority: Priority,
}

impl Writing {
    /// The method it is merged by where its asker names none: the one the
    /// host offers this viewer first, or one the repository allows.
    pub(crate) fn merge_method(
        &self,
        asked: Option<MergeMethod>,
    ) -> Result<MergeMethod, WriteRefusal> {
        match asked {
            Some(asked) if self.allowed.contains(&asked) => Ok(asked),
            Some(asked) => Err(WriteRefusal::Refused(format!(
                "{} does not allow {} merges; it allows {}",
                self.pull_request.repository,
                asked.name(),
                self.allowed
                    .iter()
                    .map(|method| method.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
            None => Ok(self
                .default_method
                .filter(|method| self.allowed.contains(method))
                .or(self.allowed.first().copied())
                .unwrap_or(MergeMethod::Merge)),
        }
    }

    fn path(&self, rest: &str) -> String {
        format!(
            "/repos/{}/pulls/{}{rest}",
            self.pull_request.repository, self.pull_request.number
        )
    }

    /// The path of it as the issue GitHub keeps of it, which holds its
    /// comments and its labels.
    fn issue_path(&self, rest: &str) -> String {
        format!(
            "/repos/{}/issues/{}{rest}",
            self.pull_request.repository, self.pull_request.number
        )
    }
}

/// What a comment on a line of the change says, and where.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LineComment {
    pub(crate) path: String,
    pub(crate) line: u64,
    pub(crate) start_line: Option<u64>,
    /// Whether it is on the lines taken away, rather than as they are now.
    pub(crate) on_removed: bool,
    pub(crate) body: String,
}

/// What a review decides.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Verdict {
    Approve,
    RequestChanges,
    Comment,
}

/// What is changed of a pull request itself.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PullRequestEdit {
    pub(crate) title: Option<String>,
    pub(crate) body: Option<String>,
    pub(crate) base: Option<String>,
    pub(crate) open: Option<bool>,
    pub(crate) draft: Option<bool>,
    pub(crate) add_labels: Vec<String>,
    pub(crate) remove_labels: Vec<String>,
}

/// What `answer`, which made no change, says of why, in its host's words.
pub(crate) fn said(answer: &ApiAnswer) -> String {
    let body: Value = serde_json::from_slice(&answer.body).unwrap_or_default();
    let mut said = vec![
        body["message"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("GitHub answered with status {}", answer.status)),
    ];
    said.extend(
        body["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|error| error.as_str().or_else(|| error["message"].as_str()))
            .map(str::to_owned),
    );
    clean_line(&said.join(": "), SAID_CHARS)
}

/// `text` as one segment of a URL's path, whatever is in it.
fn segment(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

impl Forge {
    /// `pull_request` as it stands now, to be changed with the credential it
    /// was read with. Nothing is asked to change.
    pub(crate) async fn pull_request_to_write(
        &self,
        pull_request: &PullRequestRef,
        priority: Priority,
    ) -> Result<Writing, ForgeError> {
        let host = host_of(pull_request)?;
        let credential = self.credential(&host, None).await?;
        let (owner, name) = super::pull_requests::owner_and_name(&pull_request.repository)?;
        let node = BatchNode::new(
            "repository(owner: $owner, name: $name) { nameWithOwner viewerDefaultMergeMethod \
             mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed \
             pullRequest(number: $number) { id number state isDraft headRefOid } }",
        )
        .variable("owner", "String!", owner)
        .variable("name", "String!", name)
        .variable("number", "Int!", pull_request.number);
        let read = self
            .batched(
                &host,
                priority,
                BatchPolicy::SUMMARY,
                node,
                Some(&credential),
            )
            .await?;
        let found = &read["pullRequest"];
        let (Some(node_id), Some(head_sha)) = (found["id"].as_str(), found["headRefOid"].as_str())
        else {
            return Err(ForgeError::new(
                ForgeErrorKind::NotFound,
                format!(
                    "{host} has no pull request #{} in {}",
                    pull_request.number, pull_request.repository
                ),
            ));
        };
        let held = PullRequestRef {
            forge: ForgeKind::GitHub,
            host: host.as_str().to_owned(),
            repository: read["nameWithOwner"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            number: pull_request.number,
        };
        let held = held.normalized().ok_or_else(|| {
            ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                "the host did not say which repository holds the pull request",
            )
        })?;
        let allows = |field: &str| read[field].as_bool().unwrap_or(false);
        let allowed = [
            (MergeMethod::Merge, allows("mergeCommitAllowed")),
            (MergeMethod::Squash, allows("squashMergeAllowed")),
            (MergeMethod::Rebase, allows("rebaseMergeAllowed")),
        ];
        Ok(Writing {
            pull_request: held,
            head_sha: head_sha.to_owned(),
            state: pull_request_state(&found["state"]),
            is_draft: found["isDraft"].as_bool().unwrap_or_default(),
            host,
            node_id: node_id.to_owned(),
            allowed: allowed
                .into_iter()
                .filter_map(|(method, allowed)| allowed.then_some(method))
                .collect(),
            default_method: MergeMethod::of(&read["viewerDefaultMergeMethod"]),
            credential,
            priority,
        })
    }

    /// Has the host of `writing` make a change: `method` of the REST `path`.
    async fn change(
        &self,
        writing: &Writing,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, WriteRefusal> {
        let request = ApiRequest::send(writing.host.clone(), method, path, body)
            .priority(writing.priority)
            .pinned(writing.credential.clone());
        let answer = self.call(request).await;
        self.forget_pull_request(&writing.pull_request);
        changed(answer)
    }

    /// Has the host of `writing` make the GraphQL `mutation`.
    async fn mutate(
        &self,
        writing: &Writing,
        mutation: &str,
        variables: Value,
    ) -> Result<Value, WriteRefusal> {
        let request = ApiRequest::graphql(writing.host.clone(), mutation, variables)
            .priority(writing.priority)
            .pinned(writing.credential.clone());
        let answer = self.call(request).await;
        self.forget_pull_request(&writing.pull_request);
        let answer = changed(answer)?;
        // A mutation is answered with what it did beside why it did not.
        let errors = answer["errors"].as_array().into_iter().flatten();
        let refused = errors
            .filter_map(|error| error["message"].as_str())
            .collect::<Vec<_>>();
        if refused.is_empty() {
            Ok(answer["data"].clone())
        } else {
            Err(WriteRefusal::Refused(clean_line(
                &refused.join(": "),
                SAID_CHARS,
            )))
        }
    }

    /// Forgets what was read of `pull_request`, which was just changed.
    pub(crate) fn forget_pull_request(&self, pull_request: &PullRequestRef) {
        if let Some(key) = pull_request.normalized() {
            self.inner.pull_requests.invalidate(&key);
        }
    }

    /// What guards `branch` of `repository` on `host` against being pushed to
    /// directly. One the host does not have yet is guarded where a rule says
    /// who may make or move it, a ruleset's or a branch protection rule's
    /// pattern; the latter is shown to some credentials alone, and one that
    /// may not see any is taken to have met none.
    pub(crate) async fn branch_guard(
        &self,
        host: &ForgeHost,
        repository: &str,
        branch: &str,
        priority: Priority,
    ) -> Result<BranchGuard, ForgeError> {
        let (owner, name) = super::pull_requests::owner_and_name(repository)?;
        let node = BatchNode::new(
            "repository(owner: $owner, name: $name) { nameWithOwner defaultBranchRef { name } }",
        )
        .variable("owner", "String!", owner)
        .variable("name", "String!", name);
        let read = self
            .batched(host, priority, BatchPolicy::SUMMARY, node, None)
            .await?;
        if read
            .pointer("/defaultBranchRef/name")
            .and_then(Value::as_str)
            == Some(branch)
        {
            return Ok(BranchGuard::Default);
        }
        // Asked of REST by the name it goes by now, which sends whoever asks
        // by an old one elsewhere.
        let holder = read["nameWithOwner"].as_str().unwrap_or(repository);
        super::pull_requests::owner_and_name(holder)?;
        let spelled = segment(branch);
        let get = async |path: String| {
            let request = ApiRequest::get(host.clone(), &path).priority(priority);
            match self.call(request).await {
                Ok(answer) if answer.status == 200 => answer.json::<Value>().map(Some),
                Ok(answer) if answer.status == 404 => Ok(None),
                Ok(answer) => Err(ForgeError::new(
                    ForgeErrorKind::UpstreamUnavailable,
                    format!("{host} answered with status {}", answer.status),
                )),
                Err(error) if error.kind == ForgeErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        };
        let guarded = match get(format!("/repos/{holder}/branches/{spelled}")).await? {
            // Anything but a plain no is a yes.
            Some(found) => found["protected"] != Value::Bool(false),
            None => {
                let ruled = get(format!("/repos/{holder}/rules/branches/{spelled}"))
                    .await?
                    .as_ref()
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .any(|rule| {
                        matches!(
                            rule["type"].as_str(),
                            Some("creation" | "update" | "pull_request")
                        )
                    });
                ruled
                    || self
                        .is_under_a_protected_pattern(host, holder, branch, priority)
                        .await?
            }
        };
        Ok(if guarded {
            BranchGuard::Protected
        } else {
            BranchGuard::None
        })
    }

    /// Whether a branch protection rule of `repository` is for branches of
    /// `branch`'s name, so that it is protected the moment it is there.
    async fn is_under_a_protected_pattern(
        &self,
        host: &ForgeHost,
        repository: &str,
        branch: &str,
        priority: Priority,
    ) -> Result<bool, ForgeError> {
        let (owner, name) = super::pull_requests::owner_and_name(repository)?;
        let mut after = String::new();
        for _ in 0..MOST_RULE_PAGES {
            let asked = if after.is_empty() {
                "repository(owner: $owner, name: $name) { branchProtectionRules(first: 100) \
                 { nodes { pattern } pageInfo { hasNextPage endCursor } } }"
            } else {
                "repository(owner: $owner, name: $name) { branchProtectionRules(first: 100, \
                 after: $after) { nodes { pattern } pageInfo { hasNextPage endCursor } } }"
            };
            let mut node = BatchNode::new(asked)
                .variable("owner", "String!", owner)
                .variable("name", "String!", name);
            if !after.is_empty() {
                node = node.variable("after", "String!", after.as_str());
            }
            let read = match self
                .batched(host, priority, BatchPolicy::SUMMARY, node, None)
                .await
            {
                Ok(read) => read,
                Err(error)
                    if matches!(
                        error.kind,
                        ForgeErrorKind::Forbidden
                            | ForgeErrorKind::NotFound
                            | ForgeErrorKind::UnsupportedHostFeature
                    ) =>
                {
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            let rules = &read["branchProtectionRules"];
            let matched = rules["nodes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|rule| rule["pattern"].as_str())
                .any(|pattern| super::branch_pattern::is_for(pattern, branch));
            if matched {
                return Ok(true);
            }
            let page = &rules["pageInfo"];
            match page["endCursor"].as_str() {
                Some(cursor) if page["hasNextPage"] == Value::Bool(true) => {
                    cursor.clone_into(&mut after);
                }
                _ => return Ok(false),
            }
        }
        // More than are read may well hold one for it.
        Ok(true)
    }

    /// The name `repository` goes by now on `host`, which may have been given
    /// it since a remote was.
    pub(crate) async fn goes_by(
        &self,
        host: &ForgeHost,
        repository: &str,
        priority: Priority,
    ) -> Result<String, ForgeError> {
        let (owner, name) = super::pull_requests::owner_and_name(repository)?;
        let node = BatchNode::new("repository(owner: $owner, name: $name) { nameWithOwner }")
            .variable("owner", "String!", owner)
            .variable("name", "String!", name);
        let read = self
            .batched(host, priority, BatchPolicy::SUMMARY, node, None)
            .await?;
        let holder = read["nameWithOwner"].as_str().unwrap_or(repository);
        super::pull_requests::owner_and_name(holder)?;
        Ok(holder.to_ascii_lowercase())
    }

    /// Changes what `edit` says of the pull request itself: its title,
    /// description, base, and whether it is open.
    pub(crate) async fn edit_pull_request(
        &self,
        writing: &Writing,
        edit: &PullRequestEdit,
    ) -> Result<(), WriteRefusal> {
        let mut body = Map::new();
        for (field, value) in [
            ("title", &edit.title),
            ("body", &edit.body),
            ("base", &edit.base),
        ] {
            if let Some(value) = value {
                body.insert(field.to_owned(), json!(value));
            }
        }
        if let Some(open) = edit.open {
            body.insert(
                "state".to_owned(),
                json!(if open { "open" } else { "closed" }),
            );
        }
        if body.is_empty() {
            return Ok(());
        }
        self.change(
            writing,
            Method::PATCH,
            &writing.path(""),
            Some(Value::Object(body)),
        )
        .await
        .map(drop)
    }

    pub(crate) async fn set_draft(
        &self,
        writing: &Writing,
        draft: bool,
    ) -> Result<(), WriteRefusal> {
        let mutation = if draft {
            "mutation PullRequestDraft($id: ID!) { convertPullRequestToDraft(input: { \
             pullRequestId: $id }) { pullRequest { isDraft } } }"
        } else {
            "mutation PullRequestReady($id: ID!) { markPullRequestReadyForReview(input: { \
             pullRequestId: $id }) { pullRequest { isDraft } } }"
        };
        self.mutate(writing, mutation, json!({ "id": writing.node_id }))
            .await
            .map(drop)
    }

    pub(crate) async fn add_labels(
        &self,
        writing: &Writing,
        labels: &[String],
    ) -> Result<(), WriteRefusal> {
        self.change(
            writing,
            Method::POST,
            &writing.issue_path("/labels"),
            Some(json!({ "labels": labels })),
        )
        .await
        .map(drop)
    }

    /// Takes `label` off, which is done too where it was not on.
    pub(crate) async fn remove_label(
        &self,
        writing: &Writing,
        label: &str,
    ) -> Result<(), WriteRefusal> {
        let path = writing.issue_path(&format!("/labels/{}", segment(label)));
        match self.change(writing, Method::DELETE, &path, None).await {
            Err(WriteRefusal::Forge(error)) if error.kind == ForgeErrorKind::NotFound => Ok(()),
            answer => answer.map(drop),
        }
    }

    /// Comments on the pull request, answering where the comment is.
    pub(crate) async fn comment_on_pull_request(
        &self,
        writing: &Writing,
        body: &str,
    ) -> Result<Option<String>, WriteRefusal> {
        self.change(
            writing,
            Method::POST,
            &writing.issue_path("/comments"),
            Some(json!({ "body": body })),
        )
        .await
        .map(|answer| answer["html_url"].as_str().map(str::to_owned))
    }

    /// Refuses `thread` where it is none of the pull request's: its name
    /// reaches anything on the host, and only this pull request's repository
    /// was found to be the asker's to change.
    pub(crate) async fn guard_thread(
        &self,
        writing: &Writing,
        thread: &str,
    ) -> Result<(), WriteRefusal> {
        let answer = self
            .mutate(
                writing,
                "query PullRequestThread($thread: ID!) { node(id: $thread) { \
                 ... on PullRequestReviewThread { pullRequest { id } } } }",
                json!({ "thread": thread }),
            )
            .await
            .map_err(|refusal| match refusal {
                // It was only asked about.
                WriteRefusal::Unknown(error) => WriteRefusal::Forge(error),
                refusal => refusal,
            })?;
        if answer["node"]["pullRequest"]["id"].as_str() == Some(writing.node_id.as_str()) {
            return Ok(());
        }
        Err(WriteRefusal::Refused(
            "that thread is none of the pull request's".to_owned(),
        ))
    }

    /// Replies in `thread`, found to be the pull request's.
    pub(crate) async fn reply_in_thread(
        &self,
        writing: &Writing,
        thread: &str,
        body: &str,
    ) -> Result<Option<String>, WriteRefusal> {
        let answer = self
            .mutate(
                writing,
                "mutation ReplyInThread($thread: ID!, $body: String!) { \
                 addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $thread, \
                 body: $body }) { comment { url } } }",
                json!({ "thread": thread, "body": body }),
            )
            .await?;
        Ok(answer
            .pointer("/addPullRequestReviewThreadReply/comment/url")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// Resolves `thread`, found to be the pull request's, or opens it again.
    pub(crate) async fn resolve_thread(
        &self,
        writing: &Writing,
        thread: &str,
        resolved: bool,
    ) -> Result<(), WriteRefusal> {
        let mutation = if resolved {
            "mutation ResolveThread($thread: ID!) { resolveReviewThread(input: { threadId: \
             $thread }) { thread { isResolved } } }"
        } else {
            "mutation UnresolveThread($thread: ID!) { unresolveReviewThread(input: { threadId: \
             $thread }) { thread { isResolved } } }"
        };
        self.mutate(writing, mutation, json!({ "thread": thread }))
            .await
            .map(drop)
    }

    /// Reviews the pull request as it stands at the head it was read at,
    /// answering where the review is.
    pub(crate) async fn review_pull_request(
        &self,
        writing: &Writing,
        verdict: Verdict,
        body: Option<&str>,
        comments: &[LineComment],
    ) -> Result<Option<String>, WriteRefusal> {
        let event = match verdict {
            Verdict::Approve => "APPROVE",
            Verdict::RequestChanges => "REQUEST_CHANGES",
            Verdict::Comment => "COMMENT",
        };
        let mut review = json!({ "commit_id": writing.head_sha, "event": event });
        if let Some(body) = body {
            review["body"] = json!(body);
        }
        if !comments.is_empty() {
            review["comments"] = comments
                .iter()
                .map(|comment| {
                    let side = if comment.on_removed { "LEFT" } else { "RIGHT" };
                    let mut said = json!({
                        "path": comment.path, "line": comment.line, "side": side,
                        "body": comment.body,
                    });
                    if let Some(start) = comment.start_line {
                        said["start_line"] = json!(start);
                        said["start_side"] = json!(side);
                    }
                    said
                })
                .collect();
        }
        self.change(
            writing,
            Method::POST,
            &writing.path("/reviews"),
            Some(review),
        )
        .await
        .map(|answer| answer["html_url"].as_str().map(str::to_owned))
    }

    /// Merges the pull request now, only while its head is where it was read
    /// to be.
    pub(crate) async fn merge_pull_request(
        &self,
        writing: &Writing,
        method: MergeMethod,
        title: Option<&str>,
        message: Option<&str>,
    ) -> Result<(), WriteRefusal> {
        let mut body = json!({ "sha": writing.head_sha, "merge_method": method.name() });
        if let Some(title) = title {
            body["commit_title"] = json!(title);
        }
        if let Some(message) = message {
            body["commit_message"] = json!(message);
        }
        self.change(writing, Method::PUT, &writing.path("/merge"), Some(body))
            .await
            .map(drop)
    }

    /// Leaves the pull request for its host to merge once it may be, only
    /// while its head is where it was read to be.
    pub(crate) async fn merge_once_ready(
        &self,
        writing: &Writing,
        method: MergeMethod,
        title: Option<&str>,
        message: Option<&str>,
    ) -> Result<(), WriteRefusal> {
        self.mutate(
            writing,
            "mutation EnableAutoMerge($id: ID!, $method: PullRequestMergeMethod!, $head: \
             GitObjectID!, $title: String, $message: String) { \
             enablePullRequestAutoMerge(input: { pullRequestId: $id, mergeMethod: $method, \
             expectedHeadOid: $head, commitHeadline: $title, commitBody: $message }) { \
             pullRequest { autoMergeRequest { enabledAt } } } }",
            json!({
                "id": writing.node_id, "method": method.name().to_ascii_uppercase(),
                "head": writing.head_sha, "title": title, "message": message,
            }),
        )
        .await
        .map(drop)
    }
}

/// What a host asked to make a change answered: what it made, or why not.
fn changed(answer: Result<ApiAnswer, ForgeError>) -> Result<Value, WriteRefusal> {
    match answer {
        Ok(answer) if (200..300).contains(&answer.status) => {
            Ok(serde_json::from_slice(&answer.body).unwrap_or_default())
        }
        Ok(answer) => Err(WriteRefusal::Refused(said(&answer))),
        Err(error) if error.kind == ForgeErrorKind::UpstreamUnavailable => {
            Err(WriteRefusal::Unknown(error))
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_is_one_segment_of_a_path_whatever_is_in_it() {
        assert_eq!(segment("good first issue"), "good%20first%20issue");
        assert_eq!(
            segment("../../../merge?x#y"),
            "%2E%2E%2F%2E%2E%2F%2E%2E%2Fmerge%3Fx%23y"
        );
        assert_eq!(segment("é"), "%C3%A9");
    }
}
