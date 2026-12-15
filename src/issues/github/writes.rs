//! Writing GitHub issues, guarded against what GitHub answers as success
//! yet does not do.
//!
//! GitHub's REST API writes an issue and a pull request alike, so before an
//! issue is written GraphQL is asked which it is, and a pull request is
//! refused. An issue is written only where the repository holding it now is
//! the one found writable: GitHub answers for one transferred since from
//! wherever it lives, and a node id reaches it there, so that too is asked
//! before every write.
//!
//! GitHub drops labels and assignees a viewer without triage may not set
//! without saying so, so what it answers is compared with what was asked, and
//! the difference refused as [`IssueErrorKind::SilentWriteRejected`]. It leaves
//! a closed issue's reason as it was when closed again another way, so that
//! too is compared, and refused as [`IssueErrorKind::ReopenRequired`].
//!
//! What is asked before a write and the write itself are made with the one
//! credential the first of them resolved, so the account found to be allowed
//! is the account that writes. Every write forgets what was read of its issue,
//! which is then read afresh with whichever credential speaks for the user by
//! then.

use std::collections::BTreeSet;

use reqwest::Method;
use serde_json::{Map, Value, json};

use super::{
    Asking, Coordinates, GitHubIssues, parse,
    relationship_writes::{IssueRepo, RelationshipStep, format_partial_failure},
};
use crate::{
    forge::Priority,
    issues::IssueError,
    protocol::{
        CommentOnIssueRequest, CreateIssueRequest, IssueComment, IssueDetail, IssueErrorKind,
        IssueReactionRequest, IssueReactions, IssueRelationshipError, IssueState,
        IssueStateCategory, IssueSummary, IssueViewerPermissions, SessionTimestamp,
        SetIssueStateRequest, UpdateIssueRequest,
    },
};

const NODE_KIND_QUERY: &str = "query IssueNodeKind($owner: String!, $name: String!, $number: Int!) { \
     repository(owner: $owner, name: $name) { issueOrPullRequest(number: $number) { __typename \
     ... on Issue { id repository { nameWithOwner } } } } }";

const COMMENT_SCOPE_QUERY: &str = "query IssueCommentScope($comment: ID!) { \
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

/// Refuses a write of the issue at `coordinates` where `node`, what GitHub
/// answered for it, is not held by the repository its coordinates name: one
/// transferred since answers from wherever it lives now, which nobody found
/// writable.
fn held_by(coordinates: &Coordinates, node: &Value) -> Result<(), IssueError> {
    let holder = parse::text(&node["repository"]["nameWithOwner"]).to_ascii_lowercase();
    if holder == coordinates.repository() {
        Ok(())
    } else {
        Err(moved_away(coordinates, &holder))
    }
}

/// The refusal of a write to the issue at `coordinates`, which `holder` holds
/// now.
fn moved_away(coordinates: &Coordinates, holder: &str) -> IssueError {
    let named = coordinates.repository();
    let holder = if holder.is_empty() {
        "another repository"
    } else {
        holder
    };
    IssueError::new(
        IssueErrorKind::ReadOnly,
        format!(
            "{named}#{} has moved to {holder}, so it cannot be changed as {named}'s",
            coordinates.number
        ),
    )
}

/// Fallback detail built from verified coordinates if detail read-back
/// fails transiently after relationship mutations have already landed.
fn minimal_detail(coordinates: &Coordinates) -> IssueDetail {
    let issue = coordinates.issue();
    let state = IssueState {
        category: IssueStateCategory::Open,
        name: parse::OPEN.to_owned(),
        close_reason: None,
    };
    IssueDetail {
        states: parse::standard_states(&state),
        summary: IssueSummary {
            relationships: None,
            display_key: format!("#{}", coordinates.number),
            url: format!(
                "https://{}/{}/issues/{}",
                coordinates.host.as_str(),
                coordinates.repository(),
                coordinates.number
            ),
            issue,
            title: String::new(),
            state,
            author: None,
            labels: Vec::new(),
            assignees: Vec::new(),
            comment_count: 0,
            created_at: SessionTimestamp(0),
            updated_at: SessionTimestamp(0),
            writable: true,
        },
        body: String::new(),
        capabilities: super::capabilities(),
        viewer_permissions: IssueViewerPermissions::default(),
        comment_audiences: Vec::new(),
        linked_pull_requests: Vec::new(),
        reactions: Vec::new(),
        comments: Vec::new(),
        comments_cursor: None,
        timeline: Vec::new(),
        closed_at: None,
        relationship_errors: Vec::new(),
    }
}

impl GitHubIssues {
    /// What every write of the issue at `coordinates` is made by: its
    /// GraphQL node id, once GitHub has said that the number is an issue's —
    /// not a pull request's, which REST would write all the same — and that
    /// the issue is still the repository's whose scope was found writable.
    pub(super) async fn guard_write(
        &self,
        asking: &Asking,
        coordinates: &Coordinates,
    ) -> Result<String, IssueError> {
        let data = self
            .graphql(asking, NODE_KIND_QUERY, coordinates.variables())
            .await?;
        let node = &data["repository"]["issueOrPullRequest"];
        match node["__typename"].as_str() {
            Some("Issue") => {
                held_by(coordinates, node)?;
                Ok(parse::text(&node["id"]))
            }
            Some("PullRequest") => Err(IssueError::new(
                IssueErrorKind::InvalidInput,
                format!(
                    "#{} in {} is a pull request, not an issue",
                    coordinates.number,
                    coordinates.repository()
                ),
            )),
            _ => Err(IssueError::new(
                IssueErrorKind::NotFound,
                format!(
                    "{} has no issue #{}",
                    coordinates.repository(),
                    coordinates.number
                ),
            )),
        }
    }

    /// Refuses the comment `comment_id` where it is none of the issue
    /// `issue_id` names: a node id reaches anything on the host, and only
    /// that issue's scope was found writable.
    async fn guard_comment(
        &self,
        asking: &Asking,
        comment_id: &str,
        issue_id: &str,
    ) -> Result<(), IssueError> {
        let data = self
            .graphql(
                asking,
                COMMENT_SCOPE_QUERY,
                json!({ "comment": comment_id }),
            )
            .await?;
        if data["node"]["issue"]["id"].as_str() == Some(issue_id) {
            return Ok(());
        }
        Err(IssueError::new(
            IssueErrorKind::InvalidInput,
            "that comment is none of the issue's",
        ))
    }

    /// The issue at `coordinates`, read afresh now that it was written, or
    /// `written` where it cannot be read again at once: the write stands, so
    /// its failing to be read back is never told as a failed write, which its
    /// asker would make again.
    async fn reread(
        &self,
        asking: &Asking,
        coordinates: &Coordinates,
        written: impl FnOnce() -> IssueDetail,
    ) -> IssueDetail {
        self.forget_issue(asking, coordinates);
        match self
            .read_written(&coordinates.issue(), asking.priority)
            .await
        {
            Ok(read) => read.detail,
            Err(unread) => {
                tracing::debug!("an issue was written but not read back: {unread}");
                written()
            }
        }
    }

    pub(super) async fn create_issue(
        &self,
        request: &CreateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let (host, owner, name) = super::repository_of(&request.scope)?;
        let asking = self.asking(&host, priority).await?;
        let relationships = request.relationships.as_ref().filter(|rel| !rel.is_empty());
        let origin = IssueRepo {
            host: &host,
            repository: format!("{owner}/{name}").to_ascii_lowercase(),
        };
        let steps = match relationships {
            Some(rel) => {
                self.plan_create_relationships(&asking, &origin, rel)
                    .await?
            }
            None => Vec::new(),
        };
        let mut body = json!({ "title": request.title.trim(), "body": request.body });
        if !request.labels.is_empty() {
            body["labels"] = json!(request.labels);
        }
        if !request.assignees.is_empty() {
            body["assignees"] = json!(request.assignees);
        }
        let answer = self
            .rest(
                &asking,
                Method::POST,
                &format!("/repos/{owner}/{name}/issues"),
                Some(body),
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
        let mut relationship_errors = Vec::new();
        if !steps.is_empty() {
            let child_id = match parse::optional_text(&answer["node_id"]) {
                Some(id) => Ok(id),
                None => self.guard_write(&asking, &coordinates).await,
            };
            match child_id {
                Ok(child_id) => {
                    if let Err(error) = self
                        .apply_relationship_steps(
                            &asking,
                            &coordinates,
                            &child_id,
                            &steps,
                            Vec::new(),
                        )
                        .await
                    {
                        relationship_errors.push(IssueRelationshipError {
                            kind: error.kind,
                            message: error.message,
                        });
                    }
                }
                Err(error) => {
                    relationship_errors.push(IssueRelationshipError {
                        kind: error.kind,
                        message: format!(
                            "Could not resolve the newly filed issue to attach relationships: {}",
                            error.message
                        ),
                    });
                }
            }
        }
        let mut detail = self
            .reread(&asking, &coordinates, || {
                parse::rest_detail(&answer, coordinates.issue())
            })
            .await;
        if relationships.is_some() {
            detail.summary.relationships = Some(Box::new(
                self.fresh_relationships(&asking, &coordinates).await,
            ));
            detail.relationship_errors = relationship_errors;
        }
        Ok(detail)
    }

    pub(super) async fn update_issue(
        &self,
        request: &UpdateIssueRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let coordinates = Coordinates::of(&request.issue)?;
        let asking = self.asking(&coordinates.host, priority).await?;
        let issue_id = self.guard_write(&asking, &coordinates).await?;
        let relationships = request.relationships.as_ref().filter(|rel| !rel.is_empty());
        let steps = match relationships {
            Some(rel) => {
                self.plan_update_relationships(&asking, &coordinates, &issue_id, rel)
                    .await?
            }
            None => Vec::new(),
        };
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
        if body.is_empty() && relationships.is_none() {
            return Ok(self
                .read_issue(&request.issue, true, priority)
                .await?
                .detail);
        }
        let mut landed = Vec::new();
        let patched_answer = if !body.is_empty() {
            let answer = self
                .rest(
                    &asking,
                    Method::PATCH,
                    &coordinates.issue_path(),
                    Some(Value::Object(body)),
                )
                .await;
            self.forget_issue(&asking, &coordinates);
            let answer = match answer {
                Ok(answer) => answer,
                Err(error) => {
                    if steps.is_empty() {
                        return Err(error);
                    }
                    let remaining: Vec<_> = steps.iter().map(RelationshipStep::describe).collect();
                    return Err(IssueError::new(
                        error.kind,
                        format_partial_failure(
                            &[],
                            "update issue fields",
                            &error.message,
                            &remaining,
                        ),
                    ));
                }
            };
            let mut silently = Vec::new();
            if let Some(labels) = &request.labels {
                silently.extend(dropped(&answer, "labels", "name", labels));
            }
            if let Some(assignees) = &request.assignees {
                silently.extend(dropped(&answer, "assignees", "login", assignees));
            }
            if !silently.is_empty() {
                let reason = format!(
                    "GitHub took the change but left out {}: this account may not set them there",
                    silently.join(", ")
                );
                let message = if steps.is_empty() {
                    reason
                } else {
                    let remaining: Vec<_> = steps.iter().map(RelationshipStep::describe).collect();
                    format_partial_failure(
                        &["updated issue fields (some labels/assignees dropped)".to_owned()],
                        "apply all issue fields",
                        &reason,
                        &remaining,
                    )
                };
                return Err(IssueError::new(
                    IssueErrorKind::SilentWriteRejected,
                    message,
                ));
            }
            landed.push("updated issue fields".to_owned());
            Some(answer)
        } else {
            None
        };
        if !steps.is_empty() {
            self.apply_relationship_steps(&asking, &coordinates, &issue_id, &steps, landed)
                .await?;
        }
        let mut detail = match patched_answer {
            Some(answer) => {
                self.reread(&asking, &coordinates, || {
                    parse::rest_detail(&answer, coordinates.issue())
                })
                .await
            }
            None if steps.is_empty() => {
                self.read_issue(&request.issue, false, priority)
                    .await?
                    .detail
            }
            None => {
                // Relationship mutations already landed: never turn a transient
                // detail read-back failure into a failed write.
                self.reread(&asking, &coordinates, || minimal_detail(&coordinates))
                    .await
            }
        };
        if relationships.is_some() {
            detail.summary.relationships = Some(Box::new(
                self.fresh_relationships(&asking, &coordinates).await,
            ));
        }
        Ok(detail)
    }

    /// Moves an issue to the state its detail offers by `request.state`.
    pub(super) async fn move_issue(
        &self,
        request: &SetIssueStateRequest,
        priority: Priority,
    ) -> Result<IssueDetail, IssueError> {
        let coordinates = Coordinates::of(&request.issue)?;
        let asking = self.asking(&coordinates.host, priority).await?;
        // Read now, never from what was kept: a closed issue closed again is
        // judged by its reason as it stands. GraphQL reads an issue by its
        // number and no pull request, so what it answers may be written.
        let read = self.load_issue(&asking, &coordinates, true).await?;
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
        if !current.summary.issue.same_issue(&coordinates.issue()) {
            return Err(moved_away(&coordinates, &current.summary.issue.scope));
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
            self.set_status(&asking, &read.node_id, &status.id).await?;
            return Ok(self.reread(&asking, &coordinates, moved).await);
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
                &asking,
                Method::PATCH,
                &coordinates.issue_path(),
                Some(body),
            )
            .await;
        self.forget_issue(&asking, &coordinates);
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
        Ok(self.reread(&asking, &coordinates, moved).await)
    }

    pub(super) async fn comment_on_issue(
        &self,
        request: &CommentOnIssueRequest,
        priority: Priority,
    ) -> Result<IssueComment, IssueError> {
        let coordinates = Coordinates::of(&request.issue)?;
        let asking = self.asking(&coordinates.host, priority).await?;
        self.guard_write(&asking, &coordinates).await?;
        let answer = self
            .rest(
                &asking,
                Method::POST,
                &format!("{}/comments", coordinates.issue_path()),
                Some(json!({ "body": request.body })),
            )
            .await;
        self.forget_issue(&asking, &coordinates);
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
        let asking = self.asking(&coordinates.host, priority).await?;
        let issue_id = self.guard_write(&asking, &coordinates).await?;
        let subject = match &request.comment_id {
            Some(comment) => {
                self.guard_comment(&asking, comment, &issue_id).await?;
                comment.clone()
            }
            None => issue_id,
        };
        let mutation = if request.add {
            ADD_REACTION
        } else {
            REMOVE_REACTION
        }
        .replace("REACTIONS", parse::REACTION_FIELDS);
        let data = self
            .graphql(
                &asking,
                &mutation,
                json!({ "subject": subject, "content": content }),
            )
            .await;
        self.forget_issue(&asking, &coordinates);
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
