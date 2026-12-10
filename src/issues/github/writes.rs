//! Writing GitHub issues, guarded against what GitHub answers as success
//! yet does not do.
//!
//! GitHub's REST API writes an issue and a pull request alike, so before an
//! issue is patched GraphQL is asked which it is, and a pull request is
//! refused. It drops labels and assignees a viewer without triage may not
//! set without saying so, so what it answers is compared with what was
//! asked, and the difference refused as [`IssueErrorKind::SilentWriteRejected`].
//! It leaves a closed issue's reason as it was when closed again another
//! way, so that too is compared, and refused as
//! [`IssueErrorKind::ReopenRequired`]. Every step of one write is made with
//! the one credential its first step resolved, and every write forgets what
//! was read of its issue.

use std::collections::BTreeSet;

use reqwest::Method;
use serde_json::{Map, Value, json};

use super::{Coordinates, GitHubIssues, parse};
use crate::{
    forge::{ForgeCredential, Priority},
    issues::IssueError,
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, IssueComment, IssueDetail, IssueErrorKind,
        IssueReactionRequest, IssueReactions, IssueState, IssueStateCategory, SetIssueStateRequest,
        UpdateIssueRequest,
    },
};

const NODE_KIND_QUERY: &str = "query IssueNodeKind($owner: String!, $name: String!, $number: Int!) { \
     repository(owner: $owner, name: $name) { issueOrPullRequest(number: $number) { __typename } } }";

const COMMENT_SCOPE_QUERY: &str = "query IssueCommentScope($owner: String!, $name: String!, $number: Int!, $comment: ID!) { \
     repository(owner: $owner, name: $name) { issue(number: $number) { id } } \
     node(id: $comment) { __typename ... on IssueComment { issue { id } } } }";

const ADD_REACTION: &str = "mutation AddIssueReaction($subject: ID!, $content: ReactionContent!) { \
     addReaction(input: { subjectId: $subject, content: $content }) { \
     subject { REACTIONS } } }";

const REMOVE_REACTION: &str = "mutation RemoveIssueReaction($subject: ID!, $content: ReactionContent!) { \
     removeReaction(input: { subjectId: $subject, content: $content }) { \
     subject { REACTIONS } } }";

/// `names` as compared: lower-cased, trimmed, once each.
fn names<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    names
        .into_iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect()
}

/// What of `asked` the answer's `field` — a list of objects, each named by
/// `key` — left out.
fn dropped(answer: &Value, field: &str, key: &str, asked: &[String]) -> Vec<String> {
    let answered = names(
        answer[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item[key].as_str()),
    );
    names(asked.iter().map(String::as_str))
        .into_iter()
        .filter(|name| !answered.contains(name))
        .collect()
}

impl GitHubIssues {
    /// Refuses the number at `coordinates` where it is not an issue: a pull
    /// request, which REST would write all the same, or nothing at all.
    async fn guard_issue(
        &self,
        coordinates: &Coordinates,
        credential: &ForgeCredential,
        priority: Priority,
    ) -> Result<(), IssueError> {
        let data = self
            .graphql(
                &coordinates.host,
                NODE_KIND_QUERY,
                coordinates.variables(),
                priority,
                Some(credential),
            )
            .await?;
        match data["repository"]["issueOrPullRequest"]["__typename"].as_str() {
            Some("Issue") => Ok(()),
            Some("PullRequest") => Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                format!(
                    "#{} in {}/{} is a pull request, not an issue",
                    coordinates.number, coordinates.owner, coordinates.name
                ),
            )),
            _ => Err(IssueError::new(
                IssueErrorKind::NotFound,
                format!(
                    "{}/{} has no issue #{}",
                    coordinates.owner, coordinates.name, coordinates.number
                ),
            )),
        }
    }

    /// The issue at `coordinates`, read afresh now that `credential` wrote
    /// it, or `written` where it cannot be read again at once: the write
    /// stands, so its failing to be read back is never told as a failed
    /// write, which its asker would make again.
    async fn reread(
        &self,
        coordinates: &Coordinates,
        credential: &ForgeCredential,
        priority: Priority,
        written: impl FnOnce() -> IssueDetail,
    ) -> IssueDetail {
        let issue = coordinates.issue();
        self.forget_issue(&issue, credential);
        match self.read_written(&issue, priority).await {
            Ok(read) => read.detail,
            Err(unread) => {
                tracing::debug!("an issue was written but not read back: {unread}");
                written()
            }
        }
    }

    /// Refuses the comment `comment_id` where it is none of the issue at
    /// `coordinates`: a node id reaches anything on the host, and only this
    /// issue's scope was found writable.
    async fn guard_comment(
        &self,
        coordinates: &Coordinates,
        comment_id: &str,
        credential: &ForgeCredential,
        priority: Priority,
    ) -> Result<(), IssueError> {
        let mut variables = coordinates.variables();
        variables["comment"] = json!(comment_id);
        let data = self
            .graphql(
                &coordinates.host,
                COMMENT_SCOPE_QUERY,
                variables,
                priority,
                Some(credential),
            )
            .await?;
        let issue = data["repository"]["issue"]["id"].as_str();
        if issue.is_some() && data["node"]["issue"]["id"].as_str() == issue {
            return Ok(());
        }
        Err(IssueError::new(
            IssueErrorKind::InvalidInput,
            format!("that comment is none of #{}'s", coordinates.number),
        ))
    }

    pub(super) async fn create_issue(
        &self,
        request: &CreateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let (host, owner, name) = super::repository_of(&request.scope)?;
        let credential = self.forge().credential(&host, None).await?;
        let mut body = json!({ "title": request.title.trim(), "body": request.body });
        if !request.labels.is_empty() {
            body["labels"] = json!(request.labels);
        }
        if !request.assignees.is_empty() {
            body["assignees"] = json!(request.assignees);
        }
        let answer = self
            .rest(
                &host,
                Method::POST,
                &format!("/repos/{owner}/{name}/issues"),
                Some(body),
                priority,
                &credential,
            )
            .await?;
        let number = answer["number"].as_u64().ok_or_else(|| {
            IssueError::new(
                IssueErrorKind::UpstreamUnavailable,
                "GitHub did not say which issue it filed",
            )
        })?;
        let coordinates = Coordinates {
            host,
            owner,
            name,
            number,
        };
        Ok(self
            .reread(&coordinates, &credential, priority, || {
                parse::rest_detail(&answer, coordinates.issue())
            })
            .await)
    }

    pub(super) async fn update_issue(
        &self,
        request: &UpdateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let coordinates = Coordinates::of(&request.issue)?;
        let credential = self.forge().credential(&coordinates.host, None).await?;
        self.guard_issue(&coordinates, &credential, priority)
            .await?;
        let mut body = Map::new();
        if let Some(title) = &request.title {
            body.insert("title".into(), json!(title.trim()));
        }
        if let Some(text) = &request.body {
            body.insert("body".into(), json!(text));
        }
        if let Some(labels) = &request.labels {
            body.insert("labels".into(), json!(labels));
        }
        if let Some(assignees) = &request.assignees {
            body.insert("assignees".into(), json!(assignees));
        }
        if body.is_empty() {
            return Ok(self.read_issue(&request.issue, priority).await?.detail);
        }
        let answer = self
            .rest(
                &coordinates.host,
                Method::PATCH,
                &coordinates.issue_path(),
                Some(Value::Object(body)),
                priority,
                &credential,
            )
            .await;
        let issue = coordinates.issue();
        self.forget_issue(&issue, &credential);
        let answer = answer?;
        let mut silently = Vec::new();
        if let Some(labels) = &request.labels {
            silently.extend(dropped(&answer, "labels", "name", labels));
        }
        if let Some(assignees) = &request.assignees {
            silently.extend(dropped(&answer, "assignees", "login", assignees));
        }
        if !silently.is_empty() {
            return Err(IssueError::new(
                IssueErrorKind::SilentWriteRejected,
                format!(
                    "GitHub took the change but left out {}: this account may not set them there",
                    silently.join(", ")
                ),
            ));
        }
        Ok(self
            .reread(&coordinates, &credential, priority, || {
                parse::rest_detail(&answer, coordinates.issue())
            })
            .await)
    }

    /// Moves an issue to the state its detail offers by `request.state`.
    pub(super) async fn move_issue(
        &self,
        request: &SetIssueStateRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let coordinates = Coordinates::of(&request.issue)?;
        let credential = self.forge().credential(&coordinates.host, None).await?;
        // Read now, never from what was kept: a closed issue closed again is
        // judged by its reason as it stands. GraphQL reads an issue by its
        // number and no pull request, so what it answers may be written.
        let read = self.load_issue(&coordinates, &credential, priority).await?;
        let current = read.detail;
        let asked = request.state.trim();
        let matching = current
            .states
            .iter()
            .filter(|state| state.name.eq_ignore_ascii_case(asked))
            .collect::<Vec<_>>();
        let target = match matching.as_slice() {
            [] => {
                return Err(IssueError::new(
                    IssueErrorKind::InvalidInput,
                    format!(
                        "{asked:?} is none of the states this issue may move to: {}",
                        current
                            .states
                            .iter()
                            .map(|state| state.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ));
            }
            [one] => (*one).clone(),
            several => {
                return Err(IssueError::new(
                    IssueErrorKind::AmbiguousTransition {
                        candidates: several.iter().map(|state| state.name.clone()).collect(),
                    },
                    format!("more than one state is named {asked:?}"),
                ));
            }
        };
        let was = current.summary.state.clone();
        if target.current {
            return Ok(current);
        }
        let moved = || {
            let mut moved = current.clone();
            for state in &mut moved.states {
                state.current = state.name == target.name;
            }
            moved.summary.state = IssueState {
                category: target.category,
                name: target.name.clone(),
                close_reason: target.close_reason.clone(),
            };
            moved
        };
        if let Some(status) = read
            .planning
            .iter()
            .flat_map(|planning| &planning.statuses)
            .find(|status| status.state.name == target.name && status.is_set_by_id())
        {
            self.set_status(
                &coordinates.host,
                &read.node_id,
                &status.id,
                priority,
                &credential,
            )
            .await?;
            return Ok(self
                .reread(&coordinates, &credential, priority, moved)
                .await);
        }
        let body = match target.category {
            IssueStateCategory::Open => json!({ "state": "open", "state_reason": "reopened" }),
            _ => json!({
                "state": "closed",
                "state_reason": target.close_reason.as_deref().unwrap_or("completed"),
            }),
        };
        let answer = self
            .rest(
                &coordinates.host,
                Method::PATCH,
                &coordinates.issue_path(),
                Some(body),
                priority,
                &credential,
            )
            .await;
        self.forget_issue(&request.issue, &credential);
        let answer = answer?;
        let closed_again = was.category == IssueStateCategory::Closed
            && target.category == IssueStateCategory::Closed;
        let reason = answer["state_reason"].as_str().map(str::to_ascii_lowercase);
        if closed_again && reason != target.close_reason {
            return Err(IssueError::new(
                IssueErrorKind::ReopenRequired,
                format!(
                    "GitHub kept #{} {} as it was: reopen it before closing it as {}",
                    coordinates.number,
                    was.name.to_lowercase(),
                    target.name.to_lowercase()
                ),
            ));
        }
        Ok(self
            .reread(&coordinates, &credential, priority, moved)
            .await)
    }

    pub(super) async fn comment_on_issue(
        &self,
        request: &CommentOnIssueRequest,
        priority: Priority,
    ) -> Result<IssueComment, IssueError> {
        let coordinates = Coordinates::of(&request.issue)?;
        let credential = self.forge().credential(&coordinates.host, None).await?;
        let answer = self
            .rest(
                &coordinates.host,
                Method::POST,
                &format!("{}/comments", coordinates.issue_path()),
                Some(json!({ "body": request.body })),
                priority,
                &credential,
            )
            .await;
        self.forget_issue(&request.issue, &credential);
        parse::rest_comment(&answer?).ok_or_else(|| {
            IssueError::new(
                IssueErrorKind::UpstreamUnavailable,
                "GitHub did not say which comment it made",
            )
        })
    }

    /// Adds or takes away a reaction on an issue or one of its comments,
    /// each named by its GraphQL node id.
    pub(super) async fn react_to(
        &self,
        request: &IssueReactionRequest,
        priority: Priority,
    ) -> Result<IssueReactions, IssueError> {
        let content = parse::reaction_content(request.reaction).ok_or_else(|| {
            IssueError::new(
                IssueErrorKind::InvalidInput,
                "that is no reaction GitHub takes",
            )
        })?;
        let coordinates = Coordinates::of(&request.issue)?;
        let credential = self.forge().credential(&coordinates.host, None).await?;
        let subject = match &request.comment_id {
            Some(comment) => {
                self.guard_comment(&coordinates, comment, &credential, priority)
                    .await?;
                comment.clone()
            }
            None => self.read_issue(&request.issue, priority).await?.node_id,
        };
        let mutation = if request.add {
            ADD_REACTION
        } else {
            REMOVE_REACTION
        }
        .replace("REACTIONS", parse::REACTION_FIELDS);
        let data = self
            .graphql(
                &coordinates.host,
                &mutation,
                json!({ "subject": subject, "content": content }),
                priority,
                Some(&credential),
            )
            .await;
        self.forget_issue(&request.issue, &credential);
        let data = data?;
        let field = if request.add {
            "addReaction"
        } else {
            "removeReaction"
        };
        Ok(IssueReactions {
            reactions: parse::reaction_groups(&data[field]["subject"]["reactionGroups"]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_github_left_out_of_a_write_is_found() {
        let answer = json!({ "labels": [{ "name": "Bug" }], "assignees": [] });
        assert_eq!(
            dropped(&answer, "labels", "name", &["bug".into(), "triage".into()]),
            ["triage"]
        );
        assert_eq!(
            dropped(&answer, "assignees", "login", &["octocat".into()]),
            ["octocat"]
        );
        assert!(dropped(&answer, "labels", "name", &[]).is_empty());
    }
}
