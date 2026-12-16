//! What an Agent asks of pull requests through the Broker (ADR-0112), done
//! here for a Tool of this Server's and for a Peer's Sidekick alike: which
//! pull request is meant, reading it, listing a repository's, and reading its
//! checks' logs; and, for this Server's own Agents alone, which repositories
//! a Workspace's Agents may change. One opened from a Worktree is opened by a
//! git action ([`super::git_actions`]), held to those.
//!
//! A Workspace's Agents may change the repositories its `upstream` and
//! `origin` remotes lead to and no others, however a pull request is named:
//! every other is read with the Server's credentials lent. The configuration
//! saying where they lead is the Agent's to write, so each is one the Session
//! was pinned to before its Agent ran, too. What an Agent is offered is read
//! from the Repository's configuration file, so listing it runs nothing; a
//! change itself asks Git, which follows every rewrite of a URL.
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
        BatchPolicy, BranchGuard, BranchKey, Forge, ForgeError, ForgeHost, Priority, ci::CiRefusal,
        parse_pull_request_reference, pull_request_reading::ReadRefusal,
    },
    protocol::{
        ForgeErrorKind, ForgeKind, PinnedForgeRepository, PullRequestCiLogs,
        PullRequestCiLogsRequest, PullRequestListRequest, PullRequestListing, PullRequestReading,
        PullRequestRef, PullRequestTarget, ReadPullRequestRequest, SessionErrorCode, Workspace,
        WorkspaceId,
    },
    provider::quoted::Quoted,
    sessions::{ForgeStand, MovedRemotes, PinnedRemote, spelled_repository},
    source_control::{PushRoute, RemoteLeads, without_credentials},
};

/// The remotes whose repositories are a Workspace's own, its primary first.
const OWN_REMOTES: [&str; 2] = ["upstream", "origin"];
/// The most failed checks' names a refusal lists.
const NAMED_CHECKS: usize = 30;

/// The longest a name asked for may be, words searched for, and a URL or a
/// cursor; and the most of anything listed. What a Tool is called with is held
/// to as much before it is asked ([`crate::broker`]), and this holds whoever
/// asks, a Peer among them.
const NAME_CHARS: usize = 300;
const TEXT_CHARS: usize = 1000;
const REFERENCE_CHARS: usize = 2048;
const MOST_NAMES: usize = 50;

/// Refuses `given`, what is asked as `name`, where it runs past `most`
/// characters or holds what nobody sees.
pub(super) fn fits(name: &str, given: Option<&str>, most: usize) -> Result<(), PullRequestRefusal> {
    let Some(given) = given else {
        return Ok(());
    };
    if given.len() <= most * 4
        && given.chars().count() <= most
        && shaman_text::legible::is_legible_line(given)
    {
        return Ok(());
    }
    Err(PullRequestRefusal::Invalid(format!(
        "`{name}` must be one line of at most {most} characters, with no control or invisible \
         character in it"
    )))
}

/// Refuses `count` of what is asked as `name` where that is more than `most`.
pub(super) fn fits_many(name: &str, count: usize, most: usize) -> Result<(), PullRequestRefusal> {
    if count <= most {
        return Ok(());
    }
    Err(PullRequestRefusal::Invalid(format!(
        "`{name}` must be a list of at most {most}"
    )))
}

/// Refuses a `target` any part of which runs past what one may.
fn held_to_size(target: &PullRequestTarget) -> Result<(), PullRequestRefusal> {
    fits("url", target.url.as_deref(), REFERENCE_CHARS)?;
    fits("host", target.host.as_deref(), NAME_CHARS)?;
    fits("repository", target.repository.as_deref(), NAME_CHARS)
}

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
                 are, as whoever set them up named them:\n{}",
                Quoted::new(
                    "check-log",
                    &names
                        .iter()
                        .take(NAMED_CHECKS)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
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

/// Why a repository may not be changed: it is none of the Session's own,
/// perhaps only since its remotes `moved`.
#[derive(Clone, Debug)]
pub(crate) struct ForeignRepository {
    pub(crate) moved: Option<MovedRemotes>,
}

/// What a Session's Agents may change on a Forge now.
#[derive(Debug, Default)]
pub(crate) struct Writable {
    /// The repositories its Workspace's `upstream` and `origin` lead to, of
    /// those the Session was pinned to.
    pub(crate) own: Vec<OwnRepository>,
    /// Where either leads that the Session was not pinned to, as it does once
    /// anyone — the Agent among them — changes it.
    pub(crate) moved: Option<MovedRemotes>,
}

/// Whether `now`, a remote as it stands, leads nowhere `pinned` did not.
fn is_held(pinned: &[PinnedRemote], now: &PinnedRemote) -> bool {
    let itself = spelled_repository(&now.repository);
    let same = pinned
        .iter()
        .filter(|pinned| pinned.repository == now.repository)
        .collect::<Vec<_>>();
    !same.is_empty()
        && now.leads_to.iter().all(|leads| {
            *leads == itself || same.iter().any(|pinned| pinned.leads_to.contains(leads))
        })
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
    for name in OWN_REMOTES {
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

    /// Each of `names` that is a remote of the Repository `directory` is in
    /// and names a repository on a Forge: where it leads, and the same as a
    /// Session is pinned to it.
    async fn remotes_now(
        &self,
        directory: &Path,
        names: &[&str],
    ) -> Result<Vec<(RemoteLeads, PinnedRemote)>, String> {
        let leads = self.source_control.remote_leads(directory, names).await?;
        Ok(leads
            .into_iter()
            .filter_map(|leads| {
                let of = |url: &str| {
                    self.forge
                        .remote_target(url)
                        .map(|(host, repository)| PinnedForgeRepository {
                            host: host.as_str().to_owned(),
                            repository: repository.to_ascii_lowercase(),
                        })
                };
                let repository = of(&leads.url)?;
                let mut leads_to = Vec::new();
                for url in leads.fetches.iter().chain(&leads.pushes) {
                    let place = of(url).map_or_else(
                        || without_credentials(url).into_owned(),
                        |repository| spelled_repository(&repository),
                    );
                    if !leads_to.contains(&place) {
                        leads_to.push(place);
                    }
                }
                Some((
                    leads,
                    PinnedRemote {
                        repository,
                        leads_to,
                    },
                ))
            })
            .collect())
    }

    /// What a Session beginning in `workspace` is pinned to: where its
    /// Repository's `upstream` and `origin` lead as it stands.
    pub(crate) async fn pin_of(&self, workspace: &Workspace) -> Result<Vec<PinnedRemote>, String> {
        let Some(repository) = &workspace.repository else {
            return Ok(Vec::new());
        };
        Ok(self
            .remotes_now(&repository.metadata_directory, &OWN_REMOTES)
            .await?
            .into_iter()
            .map(|(_, pinned)| pinned)
            .collect())
    }

    /// What the Agents of the Session `stand` is of may change now: what its
    /// Workspace's remotes lead to, every rewrite followed, as far as the
    /// Session was pinned to it. Nothing, where that cannot be read. Where they
    /// lead anywhere else, the user is told as it is found.
    pub(crate) async fn writable(&self, stand: &ForgeStand) -> Writable {
        let Some(repository) = &stand.workspace.repository else {
            return Writable::default();
        };
        let now = match self
            .remotes_now(&repository.metadata_directory, &OWN_REMOTES)
            .await
        {
            Ok(now) => now,
            Err(why) => {
                tracing::warn!("where a workspace's remotes lead could not be read: {why}");
                return Writable::default();
            }
        };
        let mut writable = Writable::default();
        let mut found = Vec::new();
        for (leads, now) in now {
            let Some(host) = ForgeHost::parse(&now.repository.host) else {
                continue;
            };
            if !is_held(&stand.pinned, &now) {
                found.push(now);
            } else if self.forge.is_enabled_host(&host) {
                writable.own.push(OwnRepository {
                    remote: OWN_REMOTES
                        .into_iter()
                        .find(|name| *name == leads.name)
                        .unwrap_or_default(),
                    host,
                    repository: now.repository.repository,
                });
            }
        }
        if !found.is_empty() {
            let moved = MovedRemotes {
                pinned: stand.pinned.clone(),
                found,
            };
            self.sessions.tell_remotes_moved(stand.session, &moved);
            writable.moved = Some(moved);
        }
        writable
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

    /// Refuses a change by the Agent `stand` is of to `held`, a pull request
    /// its host says is in that repository now, asked for as `asked`, unless
    /// either is a repository its Session may change, by the name its remote
    /// gives it or the one it goes by since.
    pub(crate) async fn refuse_foreign(
        &self,
        stand: &ForgeStand,
        asked: &PullRequestRef,
        held: &PullRequestRef,
        priority: Priority,
    ) -> Result<(), ForeignRepository> {
        let Writable { own, moved } = self.writable(stand).await;
        if own.iter().any(|own| own.names(asked) || own.names(held)) {
            return Ok(());
        }
        for own in own.iter().filter(|own| own.host.as_str() == held.host) {
            let renamed = self
                .forge
                .goes_by(&own.host, &own.repository, priority)
                .await
                .is_ok_and(|name| name.eq_ignore_ascii_case(&held.repository));
            if renamed {
                return Ok(());
            }
        }
        Err(ForeignRepository { moved })
    }

    /// The Workspace of this Server's `id` names.
    pub(super) fn workspace_named(
        &self,
        id: &WorkspaceId,
    ) -> Result<Workspace, PullRequestRefusal> {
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
        held_to_size(&request.target)?;
        fits("cursor", request.cursor.as_deref(), REFERENCE_CHARS)?;
        fits_many("include", request.include.len(), MOST_NAMES)?;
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
        held_to_size(&request.target)?;
        fits("text", Some(&request.text), TEXT_CHARS)?;
        for (name, given) in [
            ("author", &request.author),
            ("head", &request.head),
            ("base", &request.base),
        ] {
            fits(name, given.as_deref(), NAME_CHARS)?;
        }
        fits_many("labels", request.labels.len(), MOST_NAMES)?;
        for label in &request.labels {
            fits("labels", Some(label), NAME_CHARS)?;
        }
        fits("cursor", request.cursor.as_deref(), REFERENCE_CHARS)?;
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
        held_to_size(&request.target)?;
        fits("check", request.check.as_deref(), NAME_CHARS)?;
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

    /// Where the push of the branch checked out at `root` along `route` leads,
    /// for the Agent `stand` is of, or why it is not pushed for it: somewhere
    /// its Session was not pinned to, or more than one place.
    pub(super) async fn agent_pushes_to(
        &self,
        stand: &ForgeStand,
        root: &Path,
        route: &PushRoute,
    ) -> Result<RemoteLeads, String> {
        let named = without_credentials(&route.remote);
        let (leads, now) = self
            .remotes_now(root, &[&route.remote])
            .await?
            .pop()
            .ok_or_else(|| {
                format!(
                    "the branch is pushed to {named:?}, which is no remote of a GitHub \
                     repository, so it is not pushed for you; push it yourself and ask again"
                )
            })?;
        let writable = self.writable(stand).await;
        let is_own = writable.own.iter().any(|own| {
            own.host.as_str() == now.repository.host && own.repository == now.repository.repository
        });
        if !is_own || !is_held(&stand.pinned, &now) {
            return Err(writable.moved.map_or_else(
                || {
                    format!(
                        "the branch is pushed to {named:?}, which is neither the workspace's \
                         upstream nor its origin, so it is not pushed for you; push it yourself \
                         and ask again"
                    )
                },
                |moved| moved.to_agent(),
            ));
        }
        if leads.pushes.len() != 1 {
            return Err(format!(
                "the remote {named:?} is pushed to in more than one place, so the branch is not \
                 pushed for you; push it yourself and ask again"
            ));
        }
        Ok(leads)
    }

    /// Why the Agent `stand` is of may not have a pull request opened of the
    /// branch checked out at `root`: the repository it would be opened in is
    /// not one its Session may change. Read as the opening reads it.
    pub(super) async fn agent_opens_in(
        &self,
        stand: &ForgeStand,
        root: &Path,
    ) -> Result<(), String> {
        let remotes = self.forge_remotes(root).await.map_err(Failure::words)?;
        let writable = self.writable(stand).await;
        let is_own = remotes.first().is_some_and(|base| {
            writable.own.iter().any(|own| {
                own.host == base.host && own.repository.eq_ignore_ascii_case(&base.repository)
            })
        });
        if is_own {
            return Ok(());
        }
        Err(writable.moved.map_or_else(
            || {
                "the pull request would be opened in a repository that is neither the workspace's \
                 upstream nor its origin"
                    .to_owned()
            },
            |moved| moved.to_agent(),
        ))
    }

    /// The URL the remote `name` of the Repository at `root`, the one a pull
    /// request is opened in, is asked at for the Agent `stand` is of; or why it
    /// is not, leading somewhere its Session was not pinned to.
    pub(super) async fn agent_asks_at(
        &self,
        stand: &ForgeStand,
        root: &Path,
        name: &str,
    ) -> Result<String, String> {
        self.agent_opens_in(stand, root).await?;
        self.remotes_now(root, &[name])
            .await?
            .pop()
            .filter(|(_, now)| is_held(&stand.pinned, now))
            .and_then(|(leads, _)| leads.fetches.into_iter().next())
            .ok_or_else(|| {
                format!("where {name:?} leads was changed meanwhile, so it was not asked")
            })
    }

    /// Why no Agent may push to the branch `route` leads to, nor open a pull
    /// request of it: it is its repository's default branch, or one its host
    /// says is protected, so what is pushed there has landed. What cannot be
    /// learnt of it refuses it too.
    ///
    /// It is asked of every repository a push there reaches, its `pushurl` and
    /// every rewrite followed, which need not be the one the remote names; the
    /// URLs it was asked of are answered, so that nothing is pushed to another.
    pub(super) async fn agent_lands_on(
        &self,
        root: &Path,
        route: &PushRoute,
        priority: Priority,
    ) -> Result<Vec<String>, String> {
        let remotes = self.forge_remotes(root).await.map_err(Failure::words)?;
        let leads = self
            .source_control
            .remote_leads(root, &[&route.remote])
            .await?
            .pop();
        let pushes = leads.map(|leads| leads.pushes).unwrap_or_default();
        let mut reached = Vec::new();
        for url in &pushes {
            // One on a host that is none known — an alias of ssh's, say — is
            // the remote's repository by another way, where it names the same.
            let known = self
                .forge
                .remote_target(url)
                .filter(|(host, _)| self.forge.is_enabled_host(host));
            let repository = known.or_else(|| {
                self.repository_meant(&remotes, &route.remote)
                    .filter(|(_, named)| {
                        crate::forge::host::repository_path(url)
                            .is_none_or(|path| path.eq_ignore_ascii_case(named))
                    })
            });
            reached.push(repository);
        }
        if pushes.is_empty() {
            reached.push(self.repository_meant(&remotes, &route.remote));
        }
        let mut guarded = None;
        for repository in reached {
            let (host, repository) =
                repository.ok_or("the branch is pushed to no repository on a GitHub host")?;
            let guard = self
                .forge
                .branch_guard(&host, &repository, &route.branch, priority)
                .await
                .map_err(|error| {
                    format!(
                        "whether {} may be pushed to directly could not be read, so it was not: {}",
                        route.branch, error.message
                    )
                })?;
            guarded = match guard {
                BranchGuard::None => continue,
                BranchGuard::Default => Some("the repository's default branch"),
                BranchGuard::Protected => Some("a protected branch"),
            };
            break;
        }
        let Some(why) = guarded else {
            return Ok(pushes);
        };
        Err(format!(
            "{} is {why}, which no agent pushes to or opens a pull request from through Shaman; \
             make a branch for the change first",
            route.branch
        ))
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

pub(super) fn refusal_response(state: &AppState, refusal: PullRequestRefusal) -> Response {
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
