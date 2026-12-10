//! What an Agent asks of pull requests through the Broker (ADR-0112), done
//! here for a Tool of this Server's and for a Peer's Sidekick alike: which
//! pull request is meant, reading it, listing a repository's, and reading its
//! checks' logs; and, for this Server's own Agents alone, which repositories
//! a Workspace's Agents may change. One opened from a Worktree is opened by a
//! git action ([`super::git_actions`]), held to those.
//!
//! A Workspace's Agents may change the repositories its `upstream` and
//! `origin` remotes name and no others, however a pull request is named:
//! every other is read with the Server's credentials lent. Which those are is
//! read from the Repository's configuration file, so asking it runs nothing.
//!
//! The three routes are asked by a Sidekick on a Peer, and nothing else, so
//! what they ask of a Forge Host is an Agent's to wait for.

use std::path::Path;

use axum::{
    Json,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};

use super::{
    AppState, decode_session_command,
    forge::forge_error_response,
    pull_requests::{Failure, PullRequests},
    session_error_response,
};
use crate::{
    forge::{
        BatchPolicy, BranchKey, Forge, ForgeError, ForgeHost, Priority, ci::CiRefusal,
        parse_pull_request_reference, pull_request_reading::ReadRefusal,
    },
    protocol::{
        ForgeErrorKind, ForgeKind, PullRequestCiLogs, PullRequestCiLogsRequest,
        PullRequestListRequest, PullRequestListing, PullRequestReading, PullRequestRef,
        PullRequestTarget, ReadPullRequestRequest, SessionErrorCode, Workspace, WorkspaceId,
    },
    source_control::{PushRoute, without_credentials},
};

/// The most failed checks' names a refusal lists.
const NAMED_CHECKS: usize = 30;

/// Why something asked of pull requests was not done.
#[derive(Debug)]
pub(crate) enum PullRequestRefusal {
    /// What was asked cannot be done as asked, as this says.
    Invalid(String),
    Forge(ForgeError),
}

impl From<ForgeError> for PullRequestRefusal {
    fn from(error: ForgeError) -> Self {
        Self::Forge(error)
    }
}

impl From<ReadRefusal> for PullRequestRefusal {
    fn from(refusal: ReadRefusal) -> Self {
        match refusal {
            ReadRefusal::Invalid(why) => Self::Invalid(why),
            ReadRefusal::Forge(error) => Self::Forge(error),
        }
    }
}

impl From<CiRefusal> for PullRequestRefusal {
    fn from(refusal: CiRefusal) -> Self {
        match refusal {
            CiRefusal::NoSuchCheck { asked, names } if names.is_empty() => Self::Invalid(format!(
                "no check named \"{asked}\" has run on the pull request's head commit, nor has any \
                 other"
            )),
            CiRefusal::NoSuchCheck { asked, names } => Self::Invalid(format!(
                "no one check is named \"{asked}\"; the checks of the pull request's head commit \
                 are: {}",
                names
                    .iter()
                    .take(NAMED_CHECKS)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            CiRefusal::Nothing(why) => Self::Invalid(why),
            CiRefusal::Forge(error) => Self::Forge(error),
        }
    }
}

impl From<Failure> for PullRequestRefusal {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Invalid(why)
            | Failure::Workspace(why)
            | Failure::Refused(why)
            | Failure::Working(why) => Self::Invalid(why),
            Failure::Forge(error) => Self::Forge(error),
        }
    }
}

/// A repository a Workspace's Agents may change: one its `upstream` or
/// `origin` remote names, on a Forge Host that is on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OwnRepository {
    pub(crate) remote: &'static str,
    pub(crate) host: ForgeHost,
    /// `owner/name`, lower-cased.
    pub(crate) repository: String,
}

impl OwnRepository {
    fn names(&self, pull_request: &PullRequestRef) -> bool {
        self.host.as_str().eq_ignore_ascii_case(&pull_request.host)
            && self
                .repository
                .eq_ignore_ascii_case(&pull_request.repository)
    }
}

/// Where what an asker leaves unsaid is read from: a Workspace, and the
/// directory whose branch's pull request is meant where none is named.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Within<'a> {
    pub(crate) workspace: Option<&'a Workspace>,
    pub(crate) directory: Option<&'a Path>,
}

/// The repositories `workspace`'s remotes name that its Agents may change,
/// its `upstream` first, read from its Repository's configuration alone.
fn own_repositories_of(forge: &Forge, workspace: &Workspace) -> Vec<OwnRepository> {
    let Some(repository) = &workspace.repository else {
        return Vec::new();
    };
    let remotes = crate::issues::remotes::remotes(&repository.metadata_directory);
    let mut own: Vec<OwnRepository> = Vec::new();
    for name in ["upstream", "origin"] {
        let Some((host, repository)) = remotes
            .iter()
            .find(|remote| remote.name == name)
            .and_then(|remote| forge.remote_target(&remote.url))
        else {
            continue;
        };
        let named = own
            .iter()
            .any(|own| own.host == host && own.repository == repository);
        if !named && forge.is_enabled_host(&host) {
            own.push(OwnRepository {
                remote: name,
                host,
                repository,
            });
        }
    }
    own
}

impl PullRequests {
    /// The repositories the Agents of `workspace` may change, its `upstream`
    /// first. Nothing is run and no host is asked.
    pub(crate) async fn own_repositories(&self, workspace: &Workspace) -> Vec<OwnRepository> {
        let forge = self.forge.clone();
        let workspace = workspace.clone();
        tokio::task::spawn_blocking(move || own_repositories_of(&forge, &workspace))
            .await
            .unwrap_or_default()
    }

    /// Learns, where only `gh` can say so, whether the hosts `workspace`'s
    /// remotes name are Forge Hosts, so that [`Self::own_repositories`] knows
    /// of them without asking.
    pub(crate) async fn learn_hosts_of(&self, workspace: &Workspace) {
        let Some(repository) = &workspace.repository else {
            return;
        };
        let directory = repository.metadata_directory.clone();
        let remotes =
            tokio::task::spawn_blocking(move || crate::issues::remotes::remotes(&directory))
                .await
                .unwrap_or_default();
        for remote in remotes {
            if matches!(remote.name.as_str(), "upstream" | "origin")
                && let Some((host, _)) = self.forge.remote_target(&remote.url)
            {
                self.forge.learn_of(&host).await;
            }
        }
    }

    pub(crate) fn forge(&self) -> &Forge {
        &self.forge
    }

    /// Whether the Agents of `workspace` may change `held`, a pull request
    /// its host says is in that repository now, asked for as `asked`: whether
    /// either is a repository of the Workspace's own, by the name its remote
    /// gives it or the one it goes by since.
    pub(crate) async fn may_change(
        &self,
        workspace: &Workspace,
        asked: &PullRequestRef,
        held: &PullRequestRef,
        priority: Priority,
    ) -> bool {
        let own = self.own_repositories(workspace).await;
        if own.iter().any(|own| own.names(asked) || own.names(held)) {
            return true;
        }
        for own in own.iter().filter(|own| own.host.as_str() == held.host) {
            let renamed = self
                .forge
                .goes_by(&own.host, &own.repository, priority)
                .await
                .is_ok_and(|name| name.eq_ignore_ascii_case(&held.repository));
            if renamed {
                return true;
            }
        }
        false
    }

    /// The Workspace of this Server's `id` names.
    fn workspace_named(&self, id: &WorkspaceId) -> Result<Workspace, PullRequestRefusal> {
        self.sessions
            .listed_workspaces()
            .into_iter()
            .find(|workspace| workspace.id == *id)
            .ok_or_else(|| {
                PullRequestRefusal::Invalid(
                    "no workspace of that server goes by that workspace_id; list_workspaces gives \
                     each one's"
                        .to_owned(),
                )
            })
    }

    /// The repositories `target` may mean where it says neither which nor a
    /// URL: those of `workspace`, or the one it names.
    async fn repositories_meant(
        &self,
        target: &PullRequestTarget,
        workspace: Option<&Workspace>,
    ) -> Result<Vec<(ForgeHost, String)>, PullRequestRefusal> {
        let own = match workspace {
            Some(workspace) => self.own_repositories(workspace).await,
            None => Vec::new(),
        };
        let asked_host = match &target.host {
            None => None,
            Some(host) => Some(ForgeHost::parse(host).ok_or_else(|| {
                PullRequestRefusal::Invalid(
                    "`host` must be a host's name, such as github.com".to_owned(),
                )
            })?),
        };
        if let Some(repository) = &target.repository {
            let repository = repository.trim().to_ascii_lowercase();
            let named = PullRequestRef {
                forge: ForgeKind::GitHub,
                host: "github.com".to_owned(),
                repository: repository.clone(),
                number: 1,
            };
            if named.normalized().is_none() {
                return Err(PullRequestRefusal::Invalid(
                    "`repository` must be written owner/name".to_owned(),
                ));
            }
            let host = asked_host.unwrap_or_else(|| {
                own.iter()
                    .find(|own| own.repository == repository)
                    .or(own.first())
                    .map_or_else(ForgeHost::github, |own| own.host.clone())
            });
            return Ok(vec![(host, repository)]);
        }
        let meant = own
            .into_iter()
            .filter(|own| asked_host.as_ref().is_none_or(|host| own.host == *host))
            .map(|own| (own.host, own.repository))
            .collect::<Vec<_>>();
        if meant.is_empty() {
            return Err(PullRequestRefusal::Invalid(
                match workspace {
                    Some(_) => {
                        "the workspace has no upstream or origin remote on a GitHub host that is \
                         turned on, so name the repository"
                    }
                    None => "name the repository, as owner/name, or a workspace of it",
                }
                .to_owned(),
            ));
        }
        Ok(meant)
    }

    /// The pull request `target` names: by its URL, or else by its number in
    /// the repository it names or `within`'s Workspace's — its `upstream`'s,
    /// and where that has none by the number its `origin`'s — or else the one
    /// the branch checked out in `within`'s directory has.
    pub(crate) async fn target(
        &self,
        target: &PullRequestTarget,
        within: Within<'_>,
        priority: Priority,
    ) -> Result<PullRequestRef, PullRequestRefusal> {
        let named = match &target.workspace_id {
            Some(id) => Some(self.workspace_named(id)?),
            None => None,
        };
        let workspace = named.as_ref().or(within.workspace);
        if let Some(url) = &target.url {
            let read = parse_pull_request_reference(url)
                .filter(|_| url.contains("://"))
                .and_then(|read| {
                    PullRequestRef {
                        forge: ForgeKind::GitHub,
                        host: read.host?,
                        repository: read.repository?,
                        number: read.number,
                    }
                    .normalized()
                });
            return read.ok_or_else(|| {
                PullRequestRefusal::Invalid(
                    "`url` must be a pull request's own page, such as \
                     https://github.com/owner/name/pull/12"
                        .to_owned(),
                )
            });
        }
        if let Some(number) = target.number {
            let meant = self.repositories_meant(target, workspace).await?;
            let at = |(host, repository): &(ForgeHost, String)| PullRequestRef {
                forge: ForgeKind::GitHub,
                host: host.as_str().to_owned(),
                repository: repository.clone(),
                number,
            };
            if number == 0 {
                return Err(PullRequestRefusal::Invalid(
                    "`number` must be a pull request's number, at least 1".to_owned(),
                ));
            }
            let [one] = &meant[..] else {
                let mut missing = None;
                for repository in &meant {
                    let pull_request = at(repository);
                    match self
                        .forge
                        .pull_request(&pull_request, priority, BatchPolicy::SUMMARY)
                        .await
                    {
                        Ok(_) => return Ok(pull_request),
                        Err(error) if error.kind == ForgeErrorKind::NotFound => {
                            missing = Some(error);
                        }
                        Err(error) => return Err(error.into()),
                    }
                }
                return Err(missing
                    .unwrap_or_else(|| {
                        ForgeError::new(ForgeErrorKind::NotFound, "there is no such pull request")
                    })
                    .into());
            };
            return Ok(at(one));
        }
        if target.repository.is_some() || target.host.is_some() {
            return Err(PullRequestRefusal::Invalid(
                "name the pull request's `number` beside its repository".to_owned(),
            ));
        }
        let directory = within
            .directory
            .filter(|_| target.workspace_id.is_none())
            .ok_or_else(|| {
                PullRequestRefusal::Invalid(
                    "name the pull request, by its `url` or its `number`".to_owned(),
                )
            })?;
        let (repository, _) = self.locate(directory).await?;
        let branch = self
            .source_control
            .branch_standing(directory)
            .await
            .map_err(PullRequestRefusal::Invalid)?
            .branch
            .ok_or_else(|| {
                PullRequestRefusal::Invalid(
                    "no branch is checked out here, so name the pull request, by its `url` or its \
                     `number`"
                        .to_owned(),
                )
            })?;
        let status = self
            .read_branch(
                directory,
                &BranchKey::new(&repository.id, &branch),
                priority,
            )
            .await?;
        match (status.pull_request, status.problem) {
            (Some(found), _) => Ok(found.pull_request),
            (None, Some(problem)) => Err(ForgeError::new(
                *problem,
                format!(
                    "the branch's pull request could not be read: {}",
                    problem.words()
                ),
            )
            .into()),
            (None, None) => Err(PullRequestRefusal::Invalid(format!(
                "the branch {} has no pull request, so name one, by its `url` or its `number`",
                crate::forge::hygiene::clean_line(&branch, 200)
            ))),
        }
    }

    pub(crate) async fn read(
        &self,
        request: &ReadPullRequestRequest,
        within: Within<'_>,
        priority: Priority,
    ) -> Result<PullRequestReading, PullRequestRefusal> {
        let pull_request = self.target(&request.target, within, priority).await?;
        Ok(self
            .forge
            .read_whole(&pull_request, request, priority)
            .await?)
    }

    pub(crate) async fn list(
        &self,
        request: &PullRequestListRequest,
        within: Within<'_>,
        priority: Priority,
    ) -> Result<PullRequestListing, PullRequestRefusal> {
        let named = match &request.target.workspace_id {
            Some(id) => Some(self.workspace_named(id)?),
            None => None,
        };
        let workspace = named.as_ref().or(within.workspace);
        let meant = self.repositories_meant(&request.target, workspace).await?;
        let (host, repository) = &meant[0];
        Ok(self
            .forge
            .list_pull_requests(host, repository, request, priority)
            .await?)
    }

    pub(crate) async fn ci_logs(
        &self,
        request: &PullRequestCiLogsRequest,
        within: Within<'_>,
        priority: Priority,
    ) -> Result<PullRequestCiLogs, PullRequestRefusal> {
        let pull_request = self.target(&request.target, within, priority).await?;
        Ok(self
            .forge
            .ci_logs(
                &pull_request,
                request.check.as_deref(),
                request.tail_lines,
                priority,
            )
            .await?)
    }

    /// Why an Agent of `workspace` may not have the branch checked out at
    /// `root` pushed to `route` or, with none, a pull request of it opened:
    /// either goes to a repository that is none of the Workspace's own. Read
    /// as the push and the opening each read where they go.
    pub(super) async fn refuse_foreign(
        &self,
        workspace: &Workspace,
        root: &Path,
        route: Option<&PushRoute>,
    ) -> Result<(), String> {
        let own = self.own_repositories(workspace).await;
        if own.is_empty() {
            return Err(
                "the workspace has no upstream or origin remote on a GitHub host that is turned on"
                    .to_owned(),
            );
        }
        let remotes = self.forge_remotes(root).await.map_err(Failure::words)?;
        let goes_to = match route {
            Some(route) => self.repository_meant(&remotes, &route.remote),
            None => remotes
                .first()
                .map(|base| (base.host.clone(), base.repository.clone())),
        };
        let is_own = goes_to.is_some_and(|(host, repository)| {
            own.iter()
                .any(|own| own.host == host && own.repository.eq_ignore_ascii_case(&repository))
        });
        if is_own {
            return Ok(());
        }
        Err(match route {
            Some(route) => format!(
                "the branch is pushed to {:?}, which is neither the workspace's upstream nor its \
                 origin, so it is not pushed for you; push it yourself and ask again",
                without_credentials(&route.remote)
            ),
            None => "the pull request would be opened in a repository that is neither the \
                     workspace's upstream nor its origin"
                .to_owned(),
        })
    }

    /// Reads `pull_request`, just changed, behind whoever changed it, and
    /// keeps what it says now on every Session linking it.
    pub(crate) fn changed_behind(&self, pull_request: PullRequestRef) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Ok(read) = this
                .forge
                .refresh_pull_request(&pull_request, Priority::Background, BatchPolicy::SUMMARY)
                .await
            {
                let detail = read.into_value();
                this.sessions.record_pull_request_snapshot(
                    &detail.pull_request,
                    Some(&detail.url),
                    &detail.snapshot,
                );
            }
        });
    }
}

fn refusal_response(state: &AppState, refusal: PullRequestRefusal) -> Response {
    match refusal {
        PullRequestRefusal::Invalid(why) => session_error_response(
            StatusCode::BAD_REQUEST,
            SessionErrorCode::InvalidCommand,
            why,
        ),
        PullRequestRefusal::Forge(error) => forge_error_response(state, &error),
    }
}

/// Answers `POST /v1/pull-requests/read`.
pub(super) async fn read_route(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<ReadPullRequestRequest>(
        &state,
        request,
        "pull request reading",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .pull_requests
        .read(&request, Within::default(), Priority::Broker)
        .await
    {
        Ok(reading) => Json(reading).into_response(),
        Err(refusal) => refusal_response(&state, refusal),
    }
}

/// Answers `POST /v1/pull-requests/list`.
pub(super) async fn list_route(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<PullRequestListRequest>(
        &state,
        request,
        "pull request listing",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .pull_requests
        .list(&request, Within::default(), Priority::Broker)
        .await
    {
        Ok(listing) => Json(listing).into_response(),
        Err(refusal) => refusal_response(&state, refusal),
    }
}

/// Answers `POST /v1/pull-requests/ci-logs`.
pub(super) async fn ci_logs_route(State(state): State<AppState>, request: Request) -> Response {
    let request = match decode_session_command::<PullRequestCiLogsRequest>(
        &state,
        request,
        "pull request checks' logs",
    )
    .await
    {
        Ok(request) => request,
        Err(response) => return response,
    };
    match state
        .pull_requests
        .ci_logs(&request, Within::default(), Priority::Broker)
        .await
    {
        Ok(logs) => Json(logs).into_response(),
        Err(refusal) => refusal_response(&state, refusal),
    }
}
