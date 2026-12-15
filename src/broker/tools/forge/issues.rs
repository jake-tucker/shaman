//! The Tools reading and changing issues (ADR-0110, ADR-0112): through the
//! Issue Trackers this Server reaches, or for a Sidekick a Remote's, read
//! with that Server's own sign-in.
//!
//! A change is refused wherever the issue's scope is none of the calling
//! Session's own Workspace's, though another of this Server's Workspaces may
//! hold it ([`IssueTrackers::for_agent_of`]): the trackers themselves hold an
//! Agent to that, so no Tool here can forget to.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    Asked, ForgeServices,
    arguments::{MOST_NAMES, TITLE_CHARS},
    reading::AGENT,
    telling::{self, ISSUE, MOST_LISTED},
};
use crate::{
    broker::tools::{BrokerTools, ToolRefusal, origins},
    forge::pull_request_reading::{BODY_BYTES, CONVERSATION_BYTES, REMARK_BYTES},
    issues::{AgentScopes, IssueTrackers},
    protocol::{
        CommentOnIssueRequest, CreateIssueRelationships, CreateIssueRequest,
        ISSUE_COMMENTS_LIST_PATH, ISSUE_DETAIL_PATH, ISSUE_LIST_PATH, ISSUE_RESOLVE_URL_PATH,
        ISSUE_SCOPES_PATH, IssueBrief, IssueChildOrder, IssueComment, IssueCommentPage,
        IssueCommentsRequest, IssueDetail, IssueDetailRequest, IssueErrorKind, IssueFilter,
        IssueListRequest, IssueListState, IssueListing, IssueParentChange, IssueRef, IssueScopeRef,
        IssueScopes, IssueSummary, IssueTrackerKind, IssueUrlRequest, Outlook, ResolvedIssueUrl,
        SetIssueStateRequest, UpdateIssueRelationships, UpdateIssueRequest, WorkspaceId,
    },
    server::operations::Origins,
    sessions::ForgeStand,
};

/// The most cursors a listing goes on from at once.
const MOST_CURSORS: usize = 200;
/// What a comment costs beside its words.
const COMMENT_OVERHEAD: usize = 160;

/// Where an answer's comments go on from: the page its tracker gave by
/// `page`, or the latest, before the comment `before` of it where that is
/// given.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct CommentsCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<String>,
}

impl CommentsCursor {
    fn spelled(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("a cursor always serializes"))
    }

    fn read(text: &str) -> Option<Self> {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(text).ok()?).ok()
    }
}

/// `origin` as the first part of a cursor's key, with nothing in it that ends
/// it: none for this Server's own.
fn origin_key(origin: &Outlook) -> String {
    match origin {
        Outlook::Local => String::new(),
        Outlook::Remote(name) => URL_SAFE_NO_PAD.encode(name),
    }
}

fn told_comment(comment: &IssueComment) -> Value {
    let (body, cut) = telling::quoted(ISSUE, &comment.body, REMARK_BYTES);
    let mut told = json!({
        "author": comment.author.as_ref().map(|author| telling::their_name(ISSUE, &author.login)),
        "created_at": telling::moment(comment.created_at),
        "body": body,
    });
    telling::with(
        &mut told,
        "url",
        comment.url.as_deref().and_then(telling::link),
    );
    telling::marked(&mut told, "internal", comment.internal);
    telling::marked(&mut told, "truncated", cut);
    told
}

/// The latest of `page`'s comments — those before `before`, where that is
/// given — within [`CONVERSATION_BYTES`], oldest first, and what reads those
/// before them. `read_by` is what `page` itself was read by.
fn told_comments(
    page: &IssueCommentPage,
    read_by: Option<&str>,
    before: Option<&str>,
) -> Result<(Vec<Value>, Option<String>), ToolRefusal> {
    let end = match before {
        None => page.comments.len(),
        Some(before) => page
            .comments
            .iter()
            .position(|comment| comment.id == before)
            .ok_or_else(|| {
                ToolRefusal::new(
                    "The place that cursor was given for is gone; leave it out to read the latest \
                     comments.",
                )
            })?,
    };
    let comments = &page.comments[..end];
    let mut spent = 0;
    let mut from = comments.len();
    while from > 0 {
        spent += comments[from - 1].body.len().min(REMARK_BYTES) + COMMENT_OVERHEAD;
        if from < comments.len() && spent > CONVERSATION_BYTES {
            break;
        }
        from -= 1;
    }
    let cursor = if from > 0 {
        Some(CommentsCursor {
            page: read_by.map(str::to_owned),
            before: Some(comments[from].id.clone()),
        })
    } else {
        page.cursor.clone().map(|page| CommentsCursor {
            page: Some(page),
            before: None,
        })
    };
    Ok((
        comments[from..].iter().map(told_comment).collect(),
        cursor.map(|cursor| cursor.spelled()),
    ))
}

fn issue_identity(
    issue: &IssueRef,
    display_key: &str,
    url: &str,
    title: &str,
    state: &str,
) -> Value {
    let mut told = json!({
        "tracker": issue.tracker.as_str(),
        "host": telling::name(&issue.host),
        "scope": telling::name(&issue.scope),
        "key": telling::name(&issue.key),
        "display_key": telling::name(display_key),
        "url": telling::link(url),
        "title": telling::title(ISSUE, title),
        "state": telling::name(state),
    });
    if !issue.site.is_empty() {
        told["site"] = json!(telling::name(&issue.site));
    }
    told
}

fn told_brief(brief: &IssueBrief) -> Value {
    let mut told = issue_identity(
        &brief.issue,
        &brief.display_key,
        &brief.url,
        &brief.title,
        &brief.state.name,
    );
    told["state_category"] = telling::word(&brief.state.category);
    told
}

fn told_child(item: &crate::protocol::ChildIssue) -> Value {
    let mut child = told_brief(&item.child);
    let names = |values: &[String]| {
        values
            .iter()
            .take(MOST_LISTED)
            .map(|s| telling::their_name(ISSUE, s))
            .collect::<Vec<_>>()
    };
    child["labels"] = json!(names(&item.labels));
    child["assignees"] = json!(names(&item.assignees));
    telling::marked(
        &mut child,
        "labels_truncated",
        item.labels_truncated || item.labels.len() > MOST_LISTED,
    );
    telling::marked(
        &mut child,
        "assignees_truncated",
        item.assignees_truncated || item.assignees.len() > MOST_LISTED,
    );
    child["open_blocker_count"] = json!(item.open_blocker_count);
    child
}

fn tell_relationships(
    told: &mut Value,
    summary: &IssueSummary,
    cursors: Option<&BTreeMap<String, String>>,
    include_children: bool,
) {
    let unavailable = Default::default();
    let rel = summary.relationships.as_deref().unwrap_or(&unavailable);
    told["parent_known"] = json!(rel.parent_known);
    told["parent"] = json!(rel.parent.as_ref().map(told_brief));
    told["open_blocker_count"] = json!(rel.open_blocker_count);
    let mut incomplete = !rel.parent_known || rel.open_blocker_count.is_none();
    if let Some(cursors) = cursors {
        let requested = |field: &str| cursors.is_empty() || cursors.contains_key(field);
        if include_children && requested("children") {
            told["children"] = json!(
                rel.children
                    .as_ref()
                    .map(|children| children.iter().map(told_child).collect::<Vec<_>>())
            );
            incomplete |= rel.children.as_ref().is_none_or(|children| {
                children
                    .iter()
                    .any(|child| child.open_blocker_count.is_none())
            });
        }
        for (field, items) in [("blocked_by", &rel.blocked_by), ("blocking", &rel.blocking)] {
            if !requested(field) {
                continue;
            }
            told[field] = json!(
                items
                    .as_ref()
                    .map(|items| items.iter().map(told_brief).collect::<Vec<_>>())
            );
            incomplete |= items.is_none();
        }
        if include_children && !rel.next_cursors.is_empty() {
            told["relationship_cursors"] = json!(rel.next_cursors);
        }
    }
    if let Some(kind) = rel.error.as_deref() {
        told["relationship_error"] = json!(
            telling::issue_refusal(&crate::issues::IssueError::new(
                kind.clone(),
                format!(
                    "The tracker could not return all relationships because {}.",
                    kind.words()
                )
            ))
            .to_string()
        );
    } else if summary.relationships.is_none() {
        told["relationship_error"] =
            json!("Update Shaman on the remote server to read issue relationships.");
    } else if incomplete {
        told["relationship_error"] =
            json!("The tracker omitted some relationships. A null blocker count is unknown.");
    }
}

fn told_summary(summary: &IssueSummary) -> Value {
    let mut told = issue_identity(
        &summary.issue,
        &summary.display_key,
        &summary.url,
        &summary.title,
        &summary.state.name,
    );
    told["author"] = json!(
        summary
            .author
            .as_ref()
            .map(|author| telling::their_name(ISSUE, &author.login))
    );
    told["labels"] = json!(
        summary
            .labels
            .iter()
            .take(MOST_LISTED)
            .map(|label| telling::their_name(ISSUE, &label.name))
            .collect::<Vec<_>>()
    );
    told["assignees"] = json!(
        summary
            .assignees
            .iter()
            .take(MOST_LISTED)
            .map(|assignee| telling::their_name(ISSUE, &assignee.login))
            .collect::<Vec<_>>()
    );
    told["comment_count"] = json!(summary.comment_count);
    told["updated_at"] = json!(telling::moment(summary.updated_at));
    told["writable"] = json!(summary.writable);
    told
}

/// When `detail` was last closed, where it is: as its Server says, or one from
/// before it said so shows in its timeline.
fn closed_at(detail: &IssueDetail) -> Option<crate::protocol::SessionTimestamp> {
    detail.closed_at.or_else(|| {
        detail
            .timeline
            .iter()
            .rev()
            .find(|event| event.kind == crate::protocol::IssueEventKind::Closed)
            .filter(|_| is_closed(detail))
            .map(|event| event.at)
    })
}

fn is_closed(detail: &IssueDetail) -> bool {
    detail.summary.state.category == crate::protocol::IssueStateCategory::Closed
}

fn told_detail(
    detail: &IssueDetail,
    timeline: bool,
    comments: Vec<Value>,
    cursor: Option<String>,
) -> Value {
    let mut told = told_summary(&detail.summary);
    let (body, cut) = telling::quoted(ISSUE, &detail.body, BODY_BYTES);
    told["note"] = json!(telling::note(ISSUE, "on its tracker"));
    told["body"] = json!(body);
    telling::marked(&mut told, "body_truncated", cut);
    told["created_at"] = json!(telling::moment(detail.summary.created_at));
    told["states"] = detail
        .states
        .iter()
        .take(MOST_LISTED)
        .map(|state| {
            let mut told = json!({
                "name": telling::name(&state.name),
                "category": telling::word(&state.category),
            });
            telling::marked(&mut told, "current", state.current);
            told
        })
        .collect();
    told["capabilities"] = telling::word(&detail.capabilities);
    telling::with(
        &mut told,
        "closed_at",
        closed_at(detail).map(telling::moment),
    );
    told["linked_pull_requests"] = detail
        .linked_pull_requests
        .iter()
        .take(MOST_LISTED)
        .map(|linked| {
            json!({
                "display_key": telling::name(&linked.display_key),
                "url": telling::link(&linked.url),
                "title": telling::title(ISSUE, &linked.title),
                "state": telling::word(&linked.state),
                "closes_issue": linked.closes_issue,
            })
        })
        .collect();
    told["comments"] = json!(comments);
    telling::with(&mut told, "comments_cursor", cursor);
    if timeline {
        told["timeline"] = detail
            .timeline
            .iter()
            .take(MOST_LISTED)
            .map(|event| {
                let mut told = json!({
                    "kind": telling::word(&event.kind),
                    "at": telling::moment(event.at),
                });
                let named = [
                    ("actor", event.actor.as_ref().map(|actor| &actor.login)),
                    ("label", event.label.as_ref()),
                    ("assignee", event.assignee.as_ref()),
                    ("state", event.state.as_ref().map(|state| &state.name)),
                ];
                for (field, value) in named {
                    telling::with(
                        &mut told,
                        field,
                        value.map(|value| telling::their_name(ISSUE, value)),
                    );
                }
                let titled = [
                    ("previous_title", &event.previous_title),
                    ("title", &event.title),
                    ("source_title", &event.source_title),
                ];
                for (field, value) in titled {
                    telling::with(
                        &mut told,
                        field,
                        value.as_deref().map(|value| telling::title(ISSUE, value)),
                    );
                }
                telling::with(
                    &mut told,
                    "source_url",
                    event.source_url.as_deref().and_then(telling::link),
                );
                told
            })
            .collect();
    }
    told
}

/// How an issue stands once it was changed.
fn told_changed(detail: &IssueDetail) -> Value {
    let mut told = told_summary(&detail.summary);
    told["note"] = json!(telling::note(ISSUE, "on its tracker"));
    if detail.summary.relationships.is_some() {
        tell_relationships(&mut told, &detail.summary, Some(&BTreeMap::new()), false);
    }
    told
}

/// `held` with `add` and without `remove`, names compared in any case.
fn changed_names(held: Vec<String>, add: &[String], remove: &[String]) -> Vec<String> {
    let among = |names: &[String], name: &str| {
        names
            .iter()
            .any(|known| known.to_lowercase() == name.to_lowercase())
    };
    let mut names = held
        .into_iter()
        .filter(|name| !among(remove, name))
        .collect::<Vec<_>>();
    for name in add {
        if !among(&names, name) && !among(remove, name) {
            names.push(name.clone());
        }
    }
    names
}

impl BrokerTools {
    /// The trackers as the calling Agent reads them, held to its own
    /// Workspace's scopes in what they say may be changed, and to none for a
    /// Sidekick, which is offered nothing that changes any.
    async fn own_trackers(
        &self,
        services: &ForgeServices,
        stand: Option<&ForgeStand>,
    ) -> IssueTrackers {
        let Some(stand) = stand else {
            return services.issues.clone();
        };
        let writable = services.pull_requests.writable(stand).await;
        let mut repositories = writable
            .own
            .iter()
            .map(|own| (own.host.as_str().to_owned(), own.repository.clone()))
            .collect::<Vec<_>>();
        // A scope goes by the name its repository has now, which may have been
        // given it since its remote was.
        let renamed = services
            .issues
            .scopes_of(&stand.workspace.id, AGENT)
            .await
            .into_iter()
            .any(|entry| {
                !repositories
                    .iter()
                    .any(|(_, own)| entry.scope.scope.eq_ignore_ascii_case(own))
            });
        if renamed {
            for own in &writable.own {
                let forge = services.pull_requests.forge();
                if let Ok(name) = forge.goes_by(&own.host, &own.repository, AGENT).await {
                    repositories.push((own.host.as_str().to_owned(), name));
                }
            }
        }
        services.issues.for_agent_of(AgentScopes {
            workspace: stand.workspace.id.clone(),
            repositories,
            moved: writable.moved.map(|moved| moved.to_agent()),
        })
    }

    /// The issue a call names: by its URL, or else by its key in the scope it
    /// names, or in those of a Workspace — its own unless another is named —
    /// the primary first.
    pub(super) async fn issue_meant(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<IssueRef, ToolRefusal> {
        let given = asked.given;
        let origin = asked.origin()?;
        let stand = self.own_stand(asked)?;
        let trackers = self.own_trackers(services, stand.as_ref()).await;
        if let Some(url) = given.reference("url")? {
            let resolved: ResolvedIssueUrl = match &origin {
                Outlook::Remote(remote) => self
                    .operations
                    .ask_forge_at(remote, ISSUE_RESOLVE_URL_PATH, &IssueUrlRequest { url })
                    .await
                    .map_err(telling::remote_refusal)?,
                Outlook::Local => trackers
                    .resolve_url_for(&url, AGENT)
                    .await
                    .map_err(|error| telling::issue_refusal(&error))?,
            };
            return Ok(resolved.issue);
        }
        let key = given
            .line("key", 64)?
            .ok_or_else(|| given.needs("url", "the issue's page, or its `key` in a repository"))?;
        let digits = key.strip_prefix('#').unwrap_or(&key);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(given.refused("key", "an issue's number, such as 12 or #12"));
        }
        let scopes = self
            .scopes_meant(services, asked, &origin, stand.as_ref())
            .await?;
        let [scope] = &scopes[..] else {
            // Its upstream's and its origin's: the first that has it.
            let mut unread = None;
            for scope in &scopes {
                let issue = scope.issue(&key);
                let read = match &origin {
                    Outlook::Local => trackers
                        .detail(&issue, false, AGENT)
                        .await
                        .map(drop)
                        .map_err(|error| {
                            (
                                error.kind == IssueErrorKind::NotFound,
                                telling::issue_refusal(&error),
                            )
                        }),
                    Outlook::Remote(remote) => self
                        .detail_at(
                            remote,
                            &IssueDetailRequest {
                                issue: issue.clone(),
                                include_timeline: false,
                                relationship_cursors: None,
                            },
                        )
                        .await
                        .map(drop)
                        .map_err(|refusal| (true, telling::remote_refusal(refusal))),
                };
                match read {
                    Ok(()) => return Ok(issue),
                    Err((true, refusal)) => unread = Some(refusal),
                    Err((false, refusal)) => return Err(refusal),
                }
            }
            return Err(unread.unwrap_or_else(|| {
                ToolRefusal::new(format!(
                    "None of the workspace's repositories has an issue {}.",
                    telling::name(&key)
                ))
            }));
        };
        Ok(scope.issue(&key))
    }

    /// The Issue Scopes a call may mean: the one it names, or a Workspace's.
    async fn scopes_meant(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
        origin: &Outlook,
        stand: Option<&ForgeStand>,
    ) -> Result<Vec<IssueScopeRef>, ToolRefusal> {
        let given = asked.given;
        let workspace = given
            .workspace()?
            .or_else(|| stand.map(|stand| stand.workspace.id.clone()));
        let named = match given.line("scope", 200)? {
            None => None,
            Some(scope) => {
                let words = scope.split_once('/').filter(|(owner, name)| {
                    crate::forge::is_repository_word(owner)
                        && crate::forge::is_repository_word(name)
                });
                if words.is_none() {
                    return Err(given.refused("scope", "a repository, written owner/name"));
                }
                Some(scope.to_ascii_lowercase())
            }
        };
        let own = match &workspace {
            Some(workspace) => self.scopes_of(services, origin, workspace).await?,
            None => Vec::new(),
        };
        if let Some(scope) = named {
            let host = own
                .iter()
                .find(|own| own.scope.eq_ignore_ascii_case(&scope))
                .or(own.first())
                .map_or_else(|| "github.com".to_owned(), |own| own.host.clone());
            return Ok(vec![IssueScopeRef {
                tracker: IssueTrackerKind::GitHub,
                host,
                site: String::new(),
                scope,
                connection_id: None,
            }]);
        }
        if own.is_empty() {
            return Err(ToolRefusal::new(if workspace.is_some() {
                "The workspace has no repository whose issues Shaman reads, so name one as \
                 `scope`, or give the issue's `url`."
            } else {
                "Name the repository as `scope`, a workspace as `workspace_id`, or the issue by \
                 its `url`."
            }));
        }
        Ok(own)
    }

    async fn scopes_of(
        &self,
        services: &ForgeServices,
        origin: &Outlook,
        workspace: &WorkspaceId,
    ) -> Result<Vec<IssueScopeRef>, ToolRefusal> {
        let entries = match origin {
            Outlook::Local => services.issues.scopes_of(workspace, AGENT).await,
            Outlook::Remote(remote) => {
                let mut scopes = self
                    .operations
                    .read_forge_at::<IssueScopes>(remote, ISSUE_SCOPES_PATH)
                    .await
                    .map_err(telling::remote_refusal)?
                    .scopes;
                scopes.retain(|entry| entry.workspace_id == *workspace);
                scopes
            }
        };
        Ok(entries.into_iter().map(|entry| entry.scope).collect())
    }

    async fn detail_at(
        &self,
        remote: &str,
        request: &IssueDetailRequest,
    ) -> Result<IssueDetail, crate::server::operations::RemoteActRefusal> {
        self.operations
            .ask_forge_at(remote, ISSUE_DETAIL_PATH, request)
            .await
    }

    pub(super) async fn read_issue(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let timeline = given.flag("include_timeline")?.unwrap_or_default();
        let cursor = match given.reference("comments_cursor")? {
            None => None,
            Some(cursor) => Some(CommentsCursor::read(&cursor).ok_or_else(|| {
                given.refused(
                    "comments_cursor",
                    "one an earlier answer gave for the issue",
                )
            })?),
        };
        let issue = self.issue_meant(services, asked).await?;
        let origin = asked.origin()?;
        let stand = self.own_stand(asked)?;
        let trackers = self.own_trackers(services, stand.as_ref()).await;
        if let Some(cursor) = cursor {
            if !given.mapped("relationship_cursors", 3)?.is_empty() {
                return Err(given.refused(
                    "relationship_cursors",
                    "a separate request without comments_cursor",
                ));
            }
            let page: IssueCommentPage = match &origin {
                Outlook::Local => trackers
                    .comments(&issue, cursor.page.as_deref(), AGENT)
                    .await
                    .map_err(|error| telling::issue_refusal(&error))?,
                Outlook::Remote(remote) => self
                    .operations
                    .ask_forge_at(
                        remote,
                        ISSUE_COMMENTS_LIST_PATH,
                        &IssueCommentsRequest {
                            issue: issue.clone(),
                            cursor: cursor.page.clone(),
                        },
                    )
                    .await
                    .map_err(telling::remote_refusal)?,
            };
            let (comments, next) =
                told_comments(&page, cursor.page.as_deref(), cursor.before.as_deref())?;
            let mut told = json!({
                "scope": telling::name(&issue.scope),
                "key": telling::name(&issue.key),
                "note": telling::note(ISSUE, "on its tracker"),
                "comments": comments,
            });
            telling::with(&mut told, "comments_cursor", next);
            return Ok(told);
        }
        let cursors: BTreeMap<_, _> = given
            .mapped("relationship_cursors", 3)?
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        if cursors.iter().any(|(key, value)| {
            !matches!(key.as_str(), "children" | "blocked_by" | "blocking") || value.is_empty()
        }) {
            return Err(given.refused(
                "relationship_cursors",
                "the relationship cursors an earlier read gave",
            ));
        }
        let request = IssueDetailRequest {
            issue,
            include_timeline: timeline,
            relationship_cursors: Some(cursors),
        };
        let detail = match &origin {
            Outlook::Local => trackers
                .read_detail(&request, AGENT)
                .await
                .map_err(|error| telling::issue_refusal(&error))?,
            Outlook::Remote(remote) => {
                let mut read = self
                    .detail_at(remote, &request)
                    .await
                    .map_err(telling::remote_refusal)?;
                // A Remote from before it said when tells it by the timeline.
                if !timeline && is_closed(&read) && read.closed_at.is_none() {
                    let timeline_request = IssueDetailRequest {
                        issue: request.issue.clone(),
                        include_timeline: true,
                        relationship_cursors: None,
                    };
                    let mut whole = self
                        .detail_at(remote, &timeline_request)
                        .await
                        .map_err(telling::remote_refusal)?;
                    whole.summary.relationships = read.summary.relationships;
                    read = whole;
                }
                read
            }
        };
        let (comments, next) = told_comments(
            &IssueCommentPage {
                comments: detail.comments.clone(),
                cursor: detail.comments_cursor.clone(),
            },
            None,
            None,
        )?;
        let mut told = told_detail(&detail, timeline, comments, next);
        tell_relationships(
            &mut told,
            &detail.summary,
            request.relationship_cursors.as_ref(),
            true,
        );
        Ok(told)
    }

    pub(super) async fn list_issues(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let origins = if asked.call.profile.is_sidekick() {
            origins::origins(asked.tool.into(), &asked.call.arguments)?
        } else {
            Origins::One(Outlook::Local)
        };
        let stand = self.own_stand(asked)?;
        let workspace = given
            .workspace()?
            .or_else(|| stand.as_ref().map(|stand| stand.workspace.id.clone()));
        if origins == Origins::Everywhere && workspace.is_some() {
            return Err(ToolRefusal::new(
                "list_issues' `workspace_id` names a workspace of one server; pass that server's \
                 `origin` beside it rather than everywhere.",
            ));
        }
        let mut request = IssueListRequest {
            workspace_ids: workspace.into_iter().collect(),
            hide_workspaces: Vec::new(),
            filter: IssueFilter {
                text: given.line("text", 200)?.unwrap_or_default(),
                state: match given.choice("state", &["open", "closed", "all"])? {
                    None | Some("open") => IssueListState::Open,
                    Some("closed") => IssueListState::Closed,
                    Some(_) => IssueListState::All,
                },
                labels: given.names("labels")?,
                assignee: given.line("assignee", 100)?,
                author: given.line("author", 100)?,
                ..IssueFilter::default()
            },
            cursors: BTreeMap::new(),
            page_size: given
                .whole("limit", 1, 100)?
                .and_then(|limit| u32::try_from(limit).ok()),
        };
        let cursors = given.mapped("cursors", MOST_CURSORS)?;
        let trackers = self.own_trackers(services, stand.as_ref()).await;
        let mut told = json!({ "note": telling::note(ISSUE, "on its tracker") });
        let (listings, unanswered) = match &origins {
            Origins::One(origin) => {
                request.cursors = cursors
                    .into_iter()
                    .map(|(key, value)| (key.to_owned(), value.to_owned()))
                    .collect();
                let listing: IssueListing = match origin {
                    Outlook::Local => trackers.list(&request, AGENT).await,
                    Outlook::Remote(remote) => self
                        .operations
                        .ask_forge_at(remote, ISSUE_LIST_PATH, &request)
                        .await
                        .map_err(telling::remote_refusal)?,
                };
                (vec![(origin.clone(), listing)], Vec::new())
            }
            Origins::Everywhere => {
                let here = std::iter::once(Outlook::Local);
                let remotes = self.operations.remote_names();
                let mut parts = here
                    .chain(remotes.into_iter().map(Outlook::Remote))
                    .map(|origin| (origin_key(&origin), origin, request.clone()))
                    .collect::<Vec<_>>();
                for (key, value) in &cursors {
                    let part = key.split_once(':').and_then(|(origin, rest)| {
                        let part = parts.iter_mut().find(|(known, ..)| known == origin)?;
                        Some((part, rest))
                    });
                    let Some((part, rest)) = part else {
                        return Err(given.refused(
                            "cursors",
                            "the object a listing of everywhere gave as `next_cursors`, with the \
                             same remotes paired",
                        ));
                    };
                    part.2.cursors.insert(rest.to_owned(), (*value).to_owned());
                }
                // A listing gone on with asks only who had more to give.
                if !cursors.is_empty() {
                    parts.retain(|(.., request)| !request.cursors.is_empty());
                }
                let mut own = None;
                let mut asked = Vec::new();
                for (_, origin, request) in parts {
                    match origin {
                        Outlook::Local => own = Some(request),
                        Outlook::Remote(name) => asked.push((name, request)),
                    }
                }
                let (here, there) = tokio::join!(
                    async {
                        match &own {
                            Some(request) => Some(trackers.list(request, AGENT).await),
                            None => None,
                        }
                    },
                    self.operations.issues_listed_by(asked)
                );
                let mut listings = here
                    .map(|listing| (Outlook::Local, listing))
                    .into_iter()
                    .collect::<Vec<_>>();
                listings.extend(there.answered);
                (listings, there.unanswered)
            }
        };
        let everywhere = origins == Origins::Everywhere;
        let mut issues = Vec::new();
        let mut next = BTreeMap::new();
        let mut errors = Vec::new();
        let mut began_again = false;
        for (origin, listing) in listings {
            began_again |= !listing.settled_cursors.is_empty();
            let key = origin_key(&origin);
            let named = match &origin {
                Outlook::Local => None,
                Outlook::Remote(name) => Some(name.clone()),
            };
            issues.extend(listing.entries.iter().take(MOST_LISTED).map(|entry| {
                let mut told = told_summary(entry);
                tell_relationships(&mut told, entry, None, false);
                telling::with(&mut told, "origin", named.clone());
                (entry.updated_at, told)
            }));
            next.extend(listing.next_cursors.into_iter().map(|(part, cursor)| {
                let part = if everywhere {
                    format!("{key}:{part}")
                } else {
                    part
                };
                (part, cursor)
            }));
            errors.extend(listing.errors.iter().take(MOST_LISTED).map(|error| {
                let mut told = json!({
                    "scopes": error
                        .scopes
                        .iter()
                        .take(MOST_LISTED)
                        .map(|scope| telling::name(scope))
                        .collect::<Vec<_>>(),
                    "why": telling::issue_refusal(&crate::issues::IssueError::new(
                        error.kind.clone(),
                        error.message.clone(),
                    ))
                    .to_string(),
                });
                telling::with(&mut told, "origin", named.clone());
                told
            }));
        }
        // One listing, whichever Server each is of.
        issues.sort_by_key(|(updated_at, _)| std::cmp::Reverse(*updated_at));
        told["issues"] = issues.into_iter().map(|(_, told)| told).collect();
        if !next.is_empty() {
            told["next_cursors"] = json!(next);
        }
        if began_again {
            told["began_again"] = json!(
                "The repositories listed have changed since those cursors were given, so some are \
                 listed from their start again: pass over any issue you were told of before."
            );
        }
        if !errors.is_empty() {
            told["errors"] = json!(errors);
        }
        if !unanswered.is_empty() {
            told["unanswered"] = json!(
                unanswered
                    .into_iter()
                    .map(origins::Unanswered::from)
                    .collect::<Vec<_>>()
            );
        }
        Ok(told)
    }

    /// How the calling Session stands, where it may change issues, and the
    /// trackers holding it to its own Workspace's.
    async fn changing(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<(ForgeStand, IssueTrackers), ToolRefusal> {
        self.may_write(asked, false).await?;
        let stand = self
            .own_stand(asked)?
            .ok_or_else(|| ToolRefusal::new("A sidekick changes nothing on a tracker itself."))?;
        let trackers = self.own_trackers(services, Some(&stand)).await;
        Ok((stand, trackers))
    }

    /// Resolves a Broker relationship target string: `"12"` / `"#12"` in
    /// `default_scope`, `"owner/name#12"` on `default_scope`'s host, or a
    /// full issue URL.
    async fn resolve_related_issue(
        &self,
        trackers: &IssueTrackers,
        given: super::arguments::Arguments<'_>,
        field: &str,
        raw: &str,
        default_scope: &IssueScopeRef,
    ) -> Result<IssueRef, ToolRefusal> {
        let raw = raw.trim();
        if raw.starts_with("https://") || raw.starts_with("http://") {
            let resolved = trackers
                .resolve_url_for(raw, AGENT)
                .await
                .map_err(|error| telling::issue_refusal(&error))?;
            return Ok(resolved.issue);
        }
        if let Some((scope_part, key_part)) = raw.split_once('#')
            && !scope_part.is_empty()
        {
            let valid_scope = scope_part.split_once('/').is_some_and(|(owner, name)| {
                crate::forge::is_repository_word(owner) && crate::forge::is_repository_word(name)
            });
            if !valid_scope
                || key_part.is_empty()
                || !key_part.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(given.refused(
                    field,
                    "an issue number (12 or #12), owner/name#12, or full issue URL",
                ));
            }
            let scope = IssueScopeRef {
                scope: scope_part.to_ascii_lowercase(),
                ..default_scope.clone()
            };
            return Ok(scope.issue(key_part));
        }
        let digits = raw.strip_prefix('#').unwrap_or(raw);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(given.refused(
                field,
                "an issue number (12 or #12), owner/name#12, or full issue URL",
            ));
        }
        Ok(default_scope.issue(digits))
    }

    async fn resolve_related_issues(
        &self,
        trackers: &IssueTrackers,
        given: super::arguments::Arguments<'_>,
        field: &str,
        raws: &[String],
        default_scope: &IssueScopeRef,
    ) -> Result<Vec<IssueRef>, ToolRefusal> {
        let mut resolved = Vec::with_capacity(raws.len());
        for raw in raws {
            resolved.push(
                self.resolve_related_issue(trackers, given, field, raw, default_scope)
                    .await?,
            );
        }
        Ok(resolved)
    }

    async fn resolve_child_order(
        &self,
        trackers: &IssueTrackers,
        given: super::arguments::Arguments<'_>,
        default_scope: &IssueScopeRef,
    ) -> Result<Option<IssueChildOrder>, ToolRefusal> {
        let before = given.reference("before_sibling")?;
        let after = given.reference("after_sibling")?;
        let position = given.choice("child_position", &["first", "last"])?;
        let count = usize::from(before.is_some())
            + usize::from(after.is_some())
            + usize::from(position.is_some());
        if count > 1 {
            return Err(ToolRefusal::new(
                "Give at most one of `before_sibling`, `after_sibling`, and `child_position`.",
            ));
        }
        if let Some(sibling) = before {
            let sibling = self
                .resolve_related_issue(trackers, given, "before_sibling", &sibling, default_scope)
                .await?;
            return Ok(Some(IssueChildOrder::Before { sibling }));
        }
        if let Some(sibling) = after {
            let sibling = self
                .resolve_related_issue(trackers, given, "after_sibling", &sibling, default_scope)
                .await?;
            return Ok(Some(IssueChildOrder::After { sibling }));
        }
        Ok(match position {
            Some("first") => Some(IssueChildOrder::First),
            Some("last") => Some(IssueChildOrder::Last),
            _ => None,
        })
    }

    pub(super) async fn create_issue(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let title = given
            .line("title", TITLE_CHARS)?
            .ok_or_else(|| given.needs("title", "what the issue is, on one line"))?;
        let body = given
            .text("body")?
            .ok_or_else(|| given.needs("body", "what there is to know of it"))?;
        let labels = given.names("labels")?;
        let assignees = given.names("assignees")?;
        let parent_raw = given.reference("parent")?;
        let blocked_by_raw = given.references("blocked_by")?;
        let subagent = asked.call.profile.forge().subagent;
        let link = !subagent && given.flag("link")?.unwrap_or(true);
        let (stand, trackers) = self.changing(services, asked).await?;
        let scopes = self
            .scopes_meant(services, asked, &Outlook::Local, Some(&stand))
            .await?;
        let default_scope = &scopes[0];
        let parent = match &parent_raw {
            Some(raw) => Some(
                self.resolve_related_issue(&trackers, given, "parent", raw, default_scope)
                    .await?,
            ),
            None => None,
        };
        let child_order = self
            .resolve_child_order(&trackers, given, default_scope)
            .await?;
        if child_order.is_some() && parent.is_none() {
            return Err(ToolRefusal::new(
                "`before_sibling`, `after_sibling`, and `child_position` require `parent` on \
                 create_issue.",
            ));
        }
        let blocked_by = self
            .resolve_related_issues(
                &trackers,
                given,
                "blocked_by",
                &blocked_by_raw,
                default_scope,
            )
            .await?;
        let relationships = CreateIssueRelationships {
            parent,
            child_order,
            blocked_by,
        };
        let relationships = (!relationships.is_empty()).then_some(relationships);
        self.may_write(asked, false).await?;
        let request = CreateIssueRequest {
            scope: scopes[0].clone(),
            title,
            body,
            labels,
            assignees,
            session_id: None,
            relationships,
        };
        let session_id = asked.call.caller.session_id();
        let operations = self.operations.clone();
        let (detail, linked) = super::writing::seen_through(async move {
            let detail = trackers.create(&request, AGENT).await?;
            let linked = !link
                || operations
                    .link_filed_issue(session_id, &detail)
                    .await
                    .is_ok();
            Ok::<_, crate::issues::IssueError>((detail, linked))
        })
        .await?
        .map_err(|error| telling::issue_refusal(&error))?;
        let mut told = told_changed(&detail);
        told["created"] = json!(true);
        let mut notes = Vec::new();
        if !linked {
            notes.push("It was filed, but could not be linked to your session.");
        }
        if !detail.relationship_errors.is_empty() {
            told["relationship_errors"] = json!(
                detail
                    .relationship_errors
                    .iter()
                    .map(|error| {
                        let kind = telling::word(&error.kind)["kind"].clone();
                        json!({
                            "kind": kind,
                            "message": telling::issue_refusal(&crate::issues::IssueError::new(
                                error.kind.clone(),
                                error.message.clone(),
                            ))
                            .to_string(),
                        })
                    })
                    .collect::<Vec<_>>()
            );
            notes.push(
                "The issue was filed, but some relationships could not be attached; use \
                 update_issue on it instead of filing again.",
            );
        }
        if !notes.is_empty() {
            told["detail"] = json!(notes.join(" "));
        }
        if subagent {
            told["next"] = json!(
                "Give this URL in your report, so that the session you work for can link it."
            );
        }
        Ok(told)
    }

    pub(super) async fn update_issue(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let title = given.line("title", TITLE_CHARS)?;
        let body = given.text("body")?;
        let [add_labels, remove_labels, add_assignees, remove_assignees] = [
            given.names("add_labels")?,
            given.names("remove_labels")?,
            given.names("add_assignees")?,
            given.names("remove_assignees")?,
        ];
        let parent_raw = given.reference("parent")?;
        let replace_parent = given.flag("replace_parent")?.unwrap_or(false);
        let clear_parent = given.flag("clear_parent")?.unwrap_or(false);
        let add_blocked_by_raw = given.references("add_blocked_by")?;
        let remove_blocked_by_raw = given.references("remove_blocked_by")?;
        if clear_parent && (parent_raw.is_some() || replace_parent) {
            return Err(ToolRefusal::new(
                "`clear_parent` cannot be combined with `parent` or `replace_parent`.",
            ));
        }
        if replace_parent && parent_raw.is_none() {
            return Err(ToolRefusal::new("`replace_parent` requires `parent`."));
        }
        let labels = !add_labels.is_empty() || !remove_labels.is_empty();
        let assignees = !add_assignees.is_empty() || !remove_assignees.is_empty();
        let (_, trackers) = self.changing(services, asked).await?;
        let issue = self.issue_meant(services, asked).await?;
        let default_scope = issue.scope_ref();
        let child_order = self
            .resolve_child_order(&trackers, given, &default_scope)
            .await?;
        if clear_parent && child_order.is_some() {
            return Err(ToolRefusal::new(
                "`clear_parent` cannot be combined with `before_sibling`, `after_sibling`, or \
                 `child_position`.",
            ));
        }
        let parent = if clear_parent {
            Some(IssueParentChange::Clear)
        } else if let Some(raw) = &parent_raw {
            Some(IssueParentChange::Set {
                parent: self
                    .resolve_related_issue(&trackers, given, "parent", raw, &default_scope)
                    .await?,
                replace_parent,
            })
        } else {
            None
        };
        let add_blocked_by = self
            .resolve_related_issues(
                &trackers,
                given,
                "add_blocked_by",
                &add_blocked_by_raw,
                &default_scope,
            )
            .await?;
        let remove_blocked_by = self
            .resolve_related_issues(
                &trackers,
                given,
                "remove_blocked_by",
                &remove_blocked_by_raw,
                &default_scope,
            )
            .await?;
        let relationships = UpdateIssueRelationships {
            parent,
            child_order,
            add_blocked_by,
            remove_blocked_by,
        };
        let relationships = (!relationships.is_empty()).then_some(relationships);
        if title.is_none() && body.is_none() && !labels && !assignees && relationships.is_none() {
            return Err(ToolRefusal::new(
                "update_issue needs something to change: a title, a body, labels, assignees, a \
                 parent, child ordering, or blockers.",
            ));
        }
        let mut request = UpdateIssueRequest {
            issue: issue.clone(),
            title,
            body,
            labels: None,
            assignees: None,
            relationships,
        };
        if labels || assignees {
            // A tracker takes them whole, so what is there now is read to its
            // end and changed, and nothing of it lost.
            let held = trackers
                .detail_to_change(&issue, AGENT)
                .await
                .map_err(|error| telling::issue_refusal(&error))?;
            if labels {
                let held = held.summary.labels.into_iter().map(|label| label.name);
                request.labels = Some(changed_names(held.collect(), &add_labels, &remove_labels));
            }
            if assignees {
                let held = held.summary.assignees.into_iter().map(|user| user.login);
                request.assignees = Some(changed_names(
                    held.collect(),
                    &add_assignees,
                    &remove_assignees,
                ));
            }
        }
        self.may_write(asked, false).await?;
        let detail =
            super::writing::seen_through(async move { trackers.update(&request, AGENT).await })
                .await?
                .map_err(|error| telling::issue_refusal(&error))?;
        Ok(told_changed(&detail))
    }

    pub(super) async fn comment_on_issue(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let body = given
            .words("body")?
            .ok_or_else(|| given.needs("body", "what to say"))?;
        let (_, trackers) = self.changing(services, asked).await?;
        let issue = self.issue_meant(services, asked).await?;
        self.may_write(asked, false).await?;
        let request = CommentOnIssueRequest {
            issue: issue.clone(),
            body,
            audience: None,
        };
        let comment =
            super::writing::seen_through(async move { trackers.comment(&request, AGENT).await })
                .await?
                .map_err(|error| telling::issue_refusal(&error))?;
        let mut told = json!({
            "scope": telling::name(&issue.scope),
            "key": telling::name(&issue.key),
            "commented": true,
        });
        telling::with(
            &mut told,
            "comment_url",
            comment.url.as_deref().and_then(telling::link),
        );
        Ok(told)
    }

    pub(super) async fn set_issue_state(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let state = given.line("state", 100)?.ok_or_else(|| {
            given.needs(
                "state",
                "the state to move it to, as read_issue's `states` name it",
            )
        })?;
        let (_, trackers) = self.changing(services, asked).await?;
        let issue = self.issue_meant(services, asked).await?;
        self.may_write(asked, false).await?;
        let request = SetIssueStateRequest { issue, state };
        let detail =
            super::writing::seen_through(async move { trackers.set_state(&request, AGENT).await })
                .await?
                .map_err(|error| telling::issue_refusal(&error))?;
        Ok(told_changed(&detail))
    }
}

const _: () = assert!(MOST_NAMES <= MOST_LISTED);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SessionTimestamp;

    fn comment(id: &str, bytes: usize) -> IssueComment {
        IssueComment {
            id: id.into(),
            author: None,
            body: "x".repeat(bytes),
            created_at: SessionTimestamp(1),
            updated_at: None,
            url: None,
            internal: false,
            reactions: Vec::new(),
        }
    }

    #[test]
    fn the_latest_comments_come_first_and_the_rest_by_cursor() {
        let page = IssueCommentPage {
            comments: (0..10)
                .map(|at| comment(&format!("c{at}"), 7 * 1024))
                .collect(),
            cursor: Some("older".into()),
        };
        let (latest, next) = told_comments(&page, None, None).unwrap();
        assert_eq!(latest.len(), 4, "as many as the budget holds");
        let next = CommentsCursor::read(&next.unwrap()).unwrap();
        assert_eq!(
            next,
            CommentsCursor {
                page: None,
                before: Some("c6".into())
            }
        );
        let (_, next) = told_comments(&page, None, Some("c3")).unwrap();
        assert_eq!(
            CommentsCursor::read(&next.unwrap())
                .unwrap()
                .page
                .as_deref(),
            Some("older"),
            "the page is told to its start, so its tracker's own cursor goes on"
        );
        assert!(told_comments(&page, None, Some("gone")).is_err());
        assert!(CommentsCursor::read("%%").is_none());
    }

    #[test]
    fn labels_are_changed_by_name_and_every_other_kept() {
        let held = vec!["Bug".to_owned(), "p1".to_owned()];
        assert_eq!(
            changed_names(
                held.clone(),
                &["triage".into(), "BUG".into()],
                &["P1".into()]
            ),
            ["Bug", "triage"]
        );
        assert_eq!(
            changed_names(held, &["x".into()], &["x".into()]),
            ["Bug", "p1"]
        );
    }

    /// A Remote from before it said when an issue was closed tells it by the
    /// timeline it sends, and of one open again nothing.
    #[test]
    fn when_an_issue_was_closed_is_read_of_an_older_remotes_timeline() {
        let read = |category: &str, closed_at: Value| -> IssueDetail {
            let state = json!({ "name": "Any", "category": category });
            serde_json::from_value(json!({
                "issue": { "tracker": "github", "host": "github.com", "scope": "acme/widget",
                           "key": "12" },
                "display_key": "#12", "title": "It wobbles", "state": state,
                "url": "https://github.com/acme/widget/issues/12", "labels": [],
                "assignees": [], "comment_count": 0, "created_at": 1, "updated_at": 9,
                "writable": true, "body": "", "states": [],
                "capabilities": crate::protocol::IssueCapabilities::default(),
                "viewer_permissions": crate::protocol::IssueViewerPermissions::default(),
                "timeline": [{ "kind": "closed", "at": 5 }, { "kind": "labeled", "at": 7 }],
                "closed_at": closed_at,
            }))
            .expect("a detail")
        };
        let at = |category, closed| closed_at(&read(category, closed)).map(|at| at.0);
        assert_eq!(at("closed", Value::Null), Some(5));
        assert_eq!(at("closed", json!(8)), Some(8));
        assert_eq!(at("open", Value::Null), None);
    }
}
