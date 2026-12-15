//! Issues as their Servers would say them, with no Server behind them: a [`World`] holds what each lists and answers
//! the Issues browser's asks from it, in a scene and in a test alike.

use std::collections::BTreeMap;
#[cfg(test)]
use std::path::PathBuf;

use shaman_client_model::issues::{IssueFailure, IssuesAnswer, IssuesRequest, IssuesResponse};
use shaman_client_model::pull_request_statuses::{
    PullRequestStatusesAnswer, PullRequestStatusesAsk,
};
use shaman_protocol::{
    IssueAssigneeCandidate, IssueCandidates, IssueCapabilities, IssueComment, IssueCommentPage,
    IssueDetail, IssueErrorKind, IssueEvent, IssueEventKind, IssueExternalTemplate, IssueLabel,
    IssueLinkSource, IssueLinkedPullRequest, IssueLinkedSession, IssueLinkedSessions,
    IssueLinkedSessionsEntry, IssueListError, IssueListState, IssueListing, IssueReactionGroup,
    IssueReactionKind, IssueReactions, IssueSavedView, IssueSavedViews, IssueScopeEntry,
    IssueScopeRef, IssueScopes, IssueState, IssueStateCategory, IssueStateOption, IssueSummary,
    IssueTemplate, IssueTemplates, IssueTrackerKind, IssueUser, IssueViewerPermissions, Outlook,
    PullRequestChecksState, PullRequestMergeability, PullRequestReviewDecision,
    PullRequestSnapshot, PullRequestState, PullRequestStatus, PullRequestStatuses, SessionId,
    SessionIssueLink, SessionIssueLinks, SessionSummary, SessionTimestamp, Workspace,
};

use crate::window::Window;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// The address of the image the first issue shows.
pub(crate) const SHOT: &str = "https://github.com/user-attachments/assets/5d1c";
/// What it is called.
#[cfg(test)]
pub(crate) const SHOT_ALT: &str = "The menu over the band";

/// The repositories a Workspace tracks issues in, and whether each takes any.
type Tracked = Vec<(&'static str, bool)>;

/// Every Server's issues, and what each would answer.
pub(crate) struct World {
    pub(crate) now: u64,
    /// The Workspaces of each Server, with the repositories each tracks issues in and whether each takes any.
    pub(crate) workspaces: BTreeMap<Outlook, Vec<(Workspace, Tracked)>>,
    /// The issues each Server reaches, whole.
    pub(crate) issues: BTreeMap<Outlook, Vec<IssueDetail>>,
    /// What each Server could not list.
    pub(crate) errors: BTreeMap<Outlook, Vec<IssueListError>>,
    /// Whether more stands past what is listed.
    pub(crate) more: bool,
    pub(crate) views: Vec<IssueSavedView>,
    /// The Sessions linking the first issue here.
    pub(crate) linked: Vec<IssueLinkedSession>,
    pub(crate) sessions: Vec<SessionSummary>,
    /// How pull requests' checks stand, by their numbers.
    pub(crate) checks: BTreeMap<u64, PullRequestChecksState>,
}

pub(crate) fn user(login: &str) -> IssueUser {
    IssueUser {
        id: format!("id-{login}"),
        login: login.to_owned(),
        name: None,
        avatar_url: None,
    }
}

pub(crate) fn label(name: &str, color: &str) -> IssueLabel {
    IssueLabel {
        name: name.to_owned(),
        color: Some(color.to_owned()),
        description: None,
    }
}

pub(crate) fn scope(repository: &str) -> IssueScopeRef {
    IssueScopeRef {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".to_owned(),
        site: String::new(),
        scope: repository.to_owned(),
        connection_id: None,
    }
}

pub(crate) fn state(name: &str, category: IssueStateCategory) -> IssueState {
    IssueState {
        category,
        name: name.to_owned(),
        close_reason: None,
    }
}

/// Issue `key` of `repository`, opened by `author` and last changed at `updated`.
pub(crate) fn summary(repository: &str, key: &str, title: &str, updated: u64) -> IssueSummary {
    IssueSummary {
        relationships: None,
        issue: scope(repository).issue(key),
        display_key: format!("#{key}"),
        title: title.to_owned(),
        state: state("Open", IssueStateCategory::Open),
        url: format!("https://github.com/{repository}/issues/{key}"),
        author: Some(user("ada")),
        labels: Vec::new(),
        assignees: Vec::new(),
        comment_count: 0,
        created_at: SessionTimestamp(updated.saturating_sub(3 * DAY)),
        updated_at: SessionTimestamp(updated),
        writable: true,
    }
}

/// `summary` read whole, saying `body`, with the states a repository with no planning of its own has.
pub(crate) fn detail(summary: IssueSummary, body: &str) -> IssueDetail {
    let may = summary.writable;
    let option = |name: &str, category| IssueStateOption {
        name: name.to_owned(),
        category,
        close_reason: None,
        current: name == summary.state.name,
    };
    IssueDetail {
        body: body.to_owned(),
        states: vec![
            option("Open", IssueStateCategory::Open),
            option("Completed", IssueStateCategory::Closed),
            option("Not planned", IssueStateCategory::Closed),
        ],
        capabilities: IssueCapabilities {
            labels: true,
            assignees: true,
            reactions: true,
            comments: true,
            templates: true,
            rich_text_edit: true,
            assignee_search: false,
            sub_issues: true,
            dependencies: true,
        },
        viewer_permissions: IssueViewerPermissions {
            can_edit: may,
            can_comment: may,
            can_set_state: may,
            can_label: may,
            can_assign: may,
            can_react: may,
            can_edit_relationships: may,
        },
        comment_audiences: Vec::new(),
        linked_pull_requests: Vec::new(),
        reactions: Vec::new(),
        comments: Vec::new(),
        comments_cursor: None,
        timeline: Vec::new(),
        closed_at: None,
        relationship_errors: Vec::new(),
        summary,
    }
}

pub(crate) fn comment(id: &str, login: &str, body: &str, at: u64) -> IssueComment {
    IssueComment {
        id: id.to_owned(),
        author: Some(user(login)),
        body: body.to_owned(),
        created_at: SessionTimestamp(at),
        updated_at: None,
        url: None,
        internal: false,
        reactions: Vec::new(),
    }
}

pub(crate) fn event(kind: IssueEventKind, at: u64) -> IssueEvent {
    IssueEvent {
        kind,
        actor: Some(user("lin")),
        at: SessionTimestamp(at),
        label: None,
        assignee: None,
        previous_title: None,
        title: None,
        state: None,
        source_url: None,
        source_title: None,
    }
}

pub(crate) fn reaction(kind: IssueReactionKind, count: u64, mine: bool) -> IssueReactionGroup {
    IssueReactionGroup {
        kind,
        count,
        viewer_reacted: mine,
    }
}

pub(crate) fn workspace(name: &str) -> Workspace {
    Workspace::directory(super::workspace().with_file_name(name))
}

pub(crate) fn studio() -> Outlook {
    Outlook::Remote("studio".to_owned())
}

/// What the first issue says.
const BODY: &str = "\
Opening the **scope menu** near the window's top draws it *over* the band, so its first row can't be pressed.\n\n\
1. Make the window short\n\
2. Press the scope selector\n\
3. Try to choose the first row\n\n\
<img width=\"900\" alt=\"The menu over the band\" src=\"https://github.com/user-attachments/assets/5d1c\">\n\n\
It is the anchor that is wrong, as far as I can tell:\n\n\
```rust\n\
let top = anchor.y - menu.h; // never clamped to the band\n\
```\n\n\
See also [the split view's notes](https://github.com/acme/widgets/wiki/panes).\n";

impl World {
    /// This machine's Workspaces, two repositories and a fork that takes no issues, and one of `studio`'s.
    pub(crate) fn new(now: SessionTimestamp) -> World {
        let now = now.0;
        let mut first = summary(
            "acme/widgets",
            "128",
            "The scope menu opens over the band and can't be pressed",
            now - 12 * MINUTE,
        );
        first.labels = vec![label("bug", "d73a4a"), label("desktop", "1d76db")];
        first.assignees = vec![user("lin")];
        first.comment_count = 14;
        first.created_at = SessionTimestamp(now - 2 * DAY);
        let mut whole = detail(first, BODY);
        whole.reactions = vec![
            reaction(IssueReactionKind::ThumbsUp, 4, true),
            reaction(IssueReactionKind::Eyes, 2, false),
        ];
        let mut renamed = event(IssueEventKind::Renamed, now - 47 * HOUR);
        renamed.previous_title = Some("Menu broken".to_owned());
        renamed.title = Some(whole.summary.title.clone());
        let mut labeled = event(IssueEventKind::Labeled, now - 46 * HOUR);
        labeled.label = Some("bug".to_owned());
        let mut assigned = event(IssueEventKind::Assigned, now - 45 * HOUR);
        assigned.assignee = Some("lin".to_owned());
        let mut referenced = event(IssueEventKind::Referenced, now - 3 * HOUR);
        referenced.source_title = Some("Clamp a menu to the panes".to_owned());
        referenced.source_url = Some("https://github.com/acme/widgets/pull/131".to_owned());
        whole.timeline = vec![renamed, labeled, assigned, referenced];
        let mut answered = comment(
            "c1",
            "lin",
            "I can reproduce it at `760x800`. Clamping the anchor to the band's foot does it.",
            now - 20 * HOUR,
        );
        answered.reactions = vec![reaction(IssueReactionKind::Rocket, 1, false)];
        whole.comments = vec![
            answered,
            comment(
                "c2",
                "ada",
                "Does the same go for the *Filters* menu?",
                now - 12 * MINUTE,
            ),
        ];
        whole.comments_cursor = Some("older".to_owned());
        whole.linked_pull_requests = vec![
            IssueLinkedPullRequest {
                url: "https://github.com/acme/widgets/pull/131".to_owned(),
                display_key: "#131".to_owned(),
                title: "Clamp a menu to the panes".to_owned(),
                state: PullRequestState::Open,
                closes_issue: true,
            },
            IssueLinkedPullRequest {
                url: "https://github.com/acme/widgets/pull/97".to_owned(),
                display_key: "#97".to_owned(),
                title: "Draw the Sidebar's menus with the kit's".to_owned(),
                state: PullRequestState::Merged,
                closes_issue: false,
            },
        ];
        let mut planned = summary(
            "acme/widgets",
            "121",
            "Keep the composer's draft as a Session is moved to another Workspace",
            now - 3 * HOUR,
        );
        planned.state = state("In progress", IssueStateCategory::Open);
        planned.labels = vec![label("enhancement", "a2eeef")];
        let mut outside = summary(
            "rust-lang/rustfmt",
            "6021",
            "Wrapped comments lose their indent",
            now - 2 * DAY,
        );
        outside.writable = false;
        outside.labels = vec![label("a-comments", "f7e101")];
        let gears = summary(
            "acme/gears",
            "44",
            "Teeth are counted twice on reload",
            now - 5 * DAY,
        );
        let mut remote = summary(
            "acme/studio-tools",
            "9",
            "The render queue stalls overnight",
            now - 26 * HOUR,
        );
        remote.labels = vec![label("bug", "d73a4a"), label("help wanted", "008672")];
        World {
            now,
            workspaces: BTreeMap::from([
                (
                    Outlook::Local,
                    vec![
                        (
                            workspace("widgets"),
                            vec![("acme/widgets", true), ("ada/widgets", false)],
                        ),
                        (workspace("gears"), vec![("acme/gears", true)]),
                    ],
                ),
                (
                    studio(),
                    vec![(workspace("studio-tools"), vec![("acme/studio-tools", true)])],
                ),
            ]),
            issues: BTreeMap::from([
                (
                    Outlook::Local,
                    vec![
                        whole,
                        detail(planned, "A move empties the composer."),
                        detail(
                            outside,
                            "Wrapping at the end of a doc comment loses its indent.",
                        ),
                        detail(gears, ""),
                    ],
                ),
                (studio(), vec![detail(remote, "It stops at about 3 am.")]),
            ]),
            errors: BTreeMap::new(),
            more: true,
            views: vec![IssueSavedView {
                id: "triage".to_owned(),
                name: "Triage".to_owned(),
                filter: shaman_protocol::IssueFilter::default(),
                hide_workspaces: Vec::new(),
                created_at: SessionTimestamp(now),
                updated_at: SessionTimestamp(now),
            }],
            linked: Vec::new(),
            sessions: Vec::new(),
            checks: BTreeMap::from([
                (131, PullRequestChecksState::Failure),
                (97, PullRequestChecksState::Success),
            ]),
        }
    }

    /// The whole issue `request` names as `origin` reaches it.
    pub(crate) fn issue(&mut self, origin: &Outlook, key: &str) -> Option<&mut IssueDetail> {
        self.issues
            .get_mut(origin)?
            .iter_mut()
            .find(|issue| issue.summary.issue.key == key)
    }

    /// What `origin`'s Server answers `request`.
    pub(crate) fn answer(
        &mut self,
        origin: &Outlook,
        request: &IssuesRequest,
    ) -> Result<IssuesResponse, IssueFailure> {
        let missing = || IssueFailure::new(Some(IssueErrorKind::NotFound), "no such issue");
        Ok(match request {
            IssuesRequest::Scopes => IssuesResponse::Scopes(IssueScopes {
                scopes: self
                    .workspaces
                    .get(origin)
                    .into_iter()
                    .flatten()
                    .flat_map(|(workspace, repositories)| {
                        repositories
                            .iter()
                            .enumerate()
                            .map(|(place, (repository, enabled))| IssueScopeEntry {
                                scope: scope(repository),
                                workspace_id: workspace.id.clone(),
                                primary: place == 0,
                                remote: None,
                                issues_enabled: Some(*enabled),
                                writable: true,
                            })
                    })
                    .collect(),
                url_patterns: Vec::new(),
            }),
            IssuesRequest::Workspaces => IssuesResponse::Workspaces(
                self.workspaces
                    .get(origin)
                    .into_iter()
                    .flatten()
                    .map(|(workspace, _)| workspace.clone())
                    .collect(),
            ),
            IssuesRequest::Speaks => {
                IssuesResponse::Speaks(Some(shaman_protocol::ISSUE_MENTIONS_AND_SORT_SINCE))
            }
            IssuesRequest::Sessions => IssuesResponse::Sessions(if *origin == Outlook::Local {
                self.sessions.clone()
            } else {
                Vec::new()
            }),
            IssuesRequest::List(asked) => {
                let hidden = self
                    .workspaces
                    .get(origin)
                    .into_iter()
                    .flatten()
                    .filter(|(workspace, _)| asked.hide_workspaces.contains(&workspace.id))
                    .flat_map(|(_, repositories)| repositories.iter().map(|(name, _)| *name))
                    .collect::<Vec<_>>();
                IssuesResponse::List(IssueListing {
                    entries: self
                        .issues
                        .get(origin)
                        .into_iter()
                        .flatten()
                        .map(|issue| &issue.summary)
                        .filter(|summary| {
                            let closed = summary.state.category == IssueStateCategory::Closed;
                            let wire = &asked.filter;
                            (match wire.state {
                                IssueListState::Open => !closed,
                                IssueListState::Closed => closed,
                                _ => true,
                            }) && !hidden.contains(&summary.issue.scope.as_str())
                                && summary
                                    .title
                                    .to_lowercase()
                                    .contains(&wire.text.to_lowercase())
                                && wire.labels.iter().all(|label| {
                                    summary.labels.iter().any(|held| held.name == *label)
                                })
                        })
                        .cloned()
                        .collect(),
                    next_cursors: if self.more
                        && *origin == Outlook::Local
                        && asked.cursors.is_empty()
                    {
                        BTreeMap::from([("github.com".to_owned(), "next".to_owned())])
                    } else {
                        BTreeMap::new()
                    },
                    errors: self.errors.get(origin).cloned().unwrap_or_default(),
                    ..IssueListing::default()
                })
            }
            IssuesRequest::Detail(asked) => {
                let issue = self.issue(origin, &asked.issue.key).ok_or_else(missing)?;
                IssuesResponse::Detail(Box::new(issue.clone()))
            }
            IssuesRequest::OlderComments(_) => IssuesResponse::OlderComments(IssueCommentPage {
                comments: vec![comment(
                    "c0",
                    "grace",
                    "It began with the last release.",
                    self.now - 40 * HOUR,
                )],
                cursor: None,
            }),
            IssuesRequest::LinkedSessions(asked) => {
                let linked = *origin == Outlook::Local;
                IssuesResponse::LinkedSessions(IssueLinkedSessions {
                    entries: asked
                        .issues
                        .iter()
                        .filter(|issue| linked && issue.key == "128")
                        .map(|issue| IssueLinkedSessionsEntry {
                            issue: issue.clone(),
                            sessions: self.linked.clone(),
                        })
                        .collect(),
                })
            }
            IssuesRequest::Candidates(_) => IssuesResponse::Candidates(IssueCandidates {
                assignees: ["ada", "grace", "lin"]
                    .map(|login| IssueAssigneeCandidate {
                        id: format!("id-{login}"),
                        login: login.to_owned(),
                        name: None,
                        avatar_url: None,
                    })
                    .into(),
                labels: vec![
                    label("bug", "d73a4a"),
                    label("desktop", "1d76db"),
                    label("enhancement", "a2eeef"),
                    label("good first issue", "7057ff"),
                ],
                assignee_search: false,
            }),
            IssuesRequest::Templates(_) => IssuesResponse::Templates(IssueTemplates {
                templates: vec![
                    IssueTemplate {
                        name: "Bug report".to_owned(),
                        about: "Something doesn't work as it should".to_owned(),
                        title: "Bug: ".to_owned(),
                        body: "### What happened\n\n\n### What you expected\n\n".to_owned(),
                        labels: vec!["bug".to_owned()],
                        assignees: Vec::new(),
                    },
                    IssueTemplate {
                        name: "Feature request".to_owned(),
                        about: "Something you would like it to do".to_owned(),
                        title: String::new(),
                        body: "### What you are trying to do\n\n".to_owned(),
                        labels: vec!["enhancement".to_owned()],
                        assignees: Vec::new(),
                    },
                ],
                blank_issues_enabled: true,
                external_templates: vec![IssueExternalTemplate {
                    name: "Report a vulnerability".to_owned(),
                    about: "Please don't open a public issue for one".to_owned(),
                    url: "https://github.com/acme/widgets/security/advisories/new".to_owned(),
                }],
                issues_enabled: true,
            }),
            IssuesRequest::Create(asked) => {
                let mut filed = summary(&asked.scope.scope, "140", &asked.title, self.now);
                filed.labels = asked
                    .labels
                    .iter()
                    .map(|name| label(name, "ededed"))
                    .collect();
                let filed = detail(filed, &asked.body);
                self.issues
                    .entry(origin.clone())
                    .or_default()
                    .push(filed.clone());
                IssuesResponse::Detail(Box::new(filed))
            }
            IssuesRequest::Update(asked) => {
                let issue = self.issue(origin, &asked.issue.key).ok_or_else(missing)?;
                if let Some(title) = &asked.title {
                    issue.summary.title.clone_from(title);
                }
                if let Some(body) = &asked.body {
                    issue.body.clone_from(body);
                }
                if let Some(labels) = &asked.labels {
                    issue.summary.labels =
                        labels.iter().map(|name| label(name, "ededed")).collect();
                }
                if let Some(logins) = &asked.assignees {
                    issue.summary.assignees = logins.iter().map(|login| user(login)).collect();
                }
                IssuesResponse::Detail(Box::new(issue.clone()))
            }
            IssuesRequest::SetState(asked) => {
                let issue = self.issue(origin, &asked.issue.key).ok_or_else(missing)?;
                for option in &mut issue.states {
                    option.current = option.name == asked.state;
                    if option.current {
                        issue.summary.state = state(&option.name, option.category);
                    }
                }
                IssuesResponse::Detail(Box::new(issue.clone()))
            }
            IssuesRequest::Comment(asked) => {
                let said = comment("c9", "ada", &asked.body, self.now);
                let issue = self.issue(origin, &asked.issue.key).ok_or_else(missing)?;
                issue.comments.push(said.clone());
                IssuesResponse::Comment(Box::new(said))
            }
            IssuesRequest::React(asked) => {
                let issue = self.issue(origin, &asked.issue.key).ok_or_else(missing)?;
                let held = match &asked.comment_id {
                    None => &mut issue.reactions,
                    Some(id) => {
                        &mut issue
                            .comments
                            .iter_mut()
                            .find(|comment| comment.id == *id)
                            .ok_or_else(missing)?
                            .reactions
                    }
                };
                held.retain(|group| group.kind != asked.reaction);
                if asked.add {
                    held.push(reaction(asked.reaction, 1, true));
                }
                IssuesResponse::Reactions(IssueReactions {
                    reactions: held.clone(),
                })
            }
            IssuesRequest::Link {
                session_id,
                request,
            } => {
                self.linked.push(linked(*session_id, "Linked", self.now));
                IssuesResponse::Links(SessionIssueLinks {
                    session_id: *session_id,
                    links: vec![SessionIssueLink {
                        issue: request.link.issue.clone(),
                        display_key: request.link.display_key.clone().unwrap_or_default(),
                        title: request.link.title.clone().unwrap_or_default(),
                        url: request.link.url.clone().unwrap_or_default(),
                        source: request.source,
                        linked_at: SessionTimestamp(self.now),
                    }],
                })
            }
            IssuesRequest::Unlink { session_id, .. } => {
                self.linked.retain(|held| held.session_id != *session_id);
                IssuesResponse::Links(SessionIssueLinks {
                    session_id: *session_id,
                    links: Vec::new(),
                })
            }
            IssuesRequest::SavedViews => IssuesResponse::SavedViews(IssueSavedViews {
                views: self.views.clone(),
            }),
            IssuesRequest::AddView(input) => {
                let view = self.view("added", input);
                self.views.push(view.clone());
                IssuesResponse::SavedView(Box::new(view))
            }
            IssuesRequest::ReplaceView { view_id, input } => {
                let view = self.view(view_id, input);
                for held in &mut self.views {
                    if held.id == *view_id {
                        held.clone_from(&view);
                    }
                }
                IssuesResponse::SavedView(Box::new(view))
            }
            IssuesRequest::RemoveView { view_id } => {
                self.views.retain(|view| view.id != *view_id);
                IssuesResponse::ViewRemoved
            }
            IssuesRequest::ResolveUrl(_) => return Err(missing()),
        })
    }

    fn view(&self, id: &str, input: &shaman_protocol::IssueSavedViewInput) -> IssueSavedView {
        IssueSavedView {
            id: id.to_owned(),
            name: input.name.clone(),
            filter: input.filter.clone(),
            hide_workspaces: input.hide_workspaces.clone(),
            created_at: SessionTimestamp(self.now),
            updated_at: SessionTimestamp(self.now),
        }
    }

    /// What `origin`'s Server answers of the pull requests `ask` names: the first issue's two, one's checks running and
    /// the other's done.
    pub(crate) fn statuses(&self, ask: &PullRequestStatusesAsk) -> PullRequestStatusesAnswer {
        let statuses = ask
            .pull_requests
            .iter()
            .map(|pull_request| PullRequestStatus {
                pull_request: pull_request.clone(),
                url: None,
                checks: None,
                problem: None,
                snapshot: Some(PullRequestSnapshot {
                    state: PullRequestState::Open,
                    is_draft: false,
                    title: String::new(),
                    head_branch: "topic".to_owned(),
                    base_branch: "main".to_owned(),
                    author: None,
                    checks_state: self
                        .checks
                        .get(&pull_request.number)
                        .copied()
                        .unwrap_or(PullRequestChecksState::None),
                    review_decision: PullRequestReviewDecision::None,
                    mergeability: PullRequestMergeability::Unknown,
                    additions: 0,
                    deletions: 0,
                    changed_files: 0,
                    updated_at: SessionTimestamp(self.now),
                    synced_at: SessionTimestamp(self.now),
                }),
            })
            .collect();
        PullRequestStatusesAnswer {
            id: ask.id,
            result: Ok(PullRequestStatuses { statuses }),
        }
    }

    /// Answers everything `window`'s browser asks, and what it then asks, until it asks nothing.
    pub(crate) fn settle(&mut self, window: &mut Window) {
        loop {
            let asks = window.model.issues_mut().take_asks();
            for ask in window.model.take_pull_request_asks() {
                let answer = self.statuses(&ask);
                window.model.pull_requests_mut().take_answer(answer);
            }
            if asks.is_empty() {
                return;
            }
            for ask in asks {
                let result = self.answer(&ask.origin, &ask.request);
                window
                    .model
                    .issues_mut()
                    .take_answer(IssuesAnswer { id: ask.id, result });
            }
        }
    }
}

/// A Session titled `title` linked to an issue at `at`, begun from it.
pub(crate) fn linked(session_id: SessionId, title: &str, at: u64) -> IssueLinkedSession {
    IssueLinkedSession {
        session_id,
        title: title.to_owned(),
        source: IssueLinkSource::Created,
        linked_at: SessionTimestamp(at),
    }
}

/// `origin`'s GitHub, its rate limit reached until `retry_at`.
pub(crate) fn rate_limited(retry_at: u64) -> IssueListError {
    IssueListError {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".to_owned(),
        scopes: Vec::new(),
        kind: IssueErrorKind::RateLimited {
            retry_at: Some(SessionTimestamp(retry_at)),
            secondary: false,
        },
        message: "API rate limit exceeded".to_owned(),
    }
}

/// `origin`'s GitHub, signed in to by nobody.
pub(crate) fn signed_out() -> IssueListError {
    IssueListError {
        kind: IssueErrorKind::NotConfigured,
        message: "no token".to_owned(),
        ..rate_limited(0)
    }
}

/// Opens the browser in `window` over `world`, `studio` paired, its first answers all in.
pub(crate) fn open(window: &mut Window, world: &mut World) {
    super::remotes(
        window,
        vec![super::remote(
            "studio",
            "aa:bb",
            shaman_protocol::RemoteStatus::Available,
        )],
    );
    window.open_issues_quietly();
    world.settle(window);
    window.settle_issues();
}

/// Where the fixtures' repositories are.
#[cfg(test)]
pub(crate) fn path_of(name: &str) -> PathBuf {
    super::workspace().with_file_name(name)
}
