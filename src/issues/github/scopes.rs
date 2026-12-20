//! Which GitHub repositories a Workspace's issues live in, and which URLs
//! name an issue.
//!
//! A Workspace's Repository derives its Issue Scopes from its remotes: its
//! `upstream` is its primary scope, and its `origin` a secondary one where it
//! names another repository on the same Forge Host — the fork a contributor
//! pushes to — or the primary where there is no `upstream`. Only remotes on a
//! Forge Host turned on, and one Shaman reaches as GitHub, count. Whether each
//! repository takes issues at all is read from GitHub, batched, since a fork
//! usually does not.

use std::collections::HashSet;

use futures_util::future::join_all;
use reqwest::Url;

use super::GitHubIssues;
use crate::{
    forge::{
        BatchNode, Forge, ForgeHost, Priority, is_repository_word, remote_forge_host,
        repository_path,
    },
    issues::{IssueTrackers, WorkspaceRepository, remotes},
    protocol::{IssueRef, IssueScopeEntry, IssueScopeRef, IssueTrackerKind, WorkspaceId},
};

/// The issue `url` names on one of `hosts`, and its display key:
/// `https://<host>/<owner>/<name>/issues/<number>`, anything after the
/// number — a comment's anchor, a query — let go.
pub(super) fn resolve_url(url: &str, hosts: &[ForgeHost]) -> Option<(IssueRef, String)> {
    let url = Url::parse(url.trim()).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let authority = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str()?),
        None => url.host_str()?.to_owned(),
    };
    let host = ForgeHost::parse(&authority)?;
    if !hosts.contains(&host) {
        return None;
    }
    let mut segments = url.path_segments()?;
    let owner = segments.next()?;
    let name = segments.next()?;
    if segments.next()? != "issues" {
        return None;
    }
    let number = segments.next()?;
    if !(is_repository_word(owner) && is_repository_word(name))
        || number.is_empty()
        || !number.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let number = number.parse::<u64>().ok()?;
    Some((
        IssueRef {
            tracker: IssueTrackerKind::GitHub,
            host: host.as_str().to_owned(),
            site: String::new(),
            scope: format!("{owner}/{name}").to_ascii_lowercase(),
            key: number.to_string(),
            connection_id: None,
        },
        format!("#{number}"),
    ))
}

/// A scope derived from one remote.
struct Derived {
    host: ForgeHost,
    scope: String,
    remote: String,
}

impl IssueTrackers {
    /// Derive only this workspace's primary repository, without probing GitHub
    /// for issue settings or inspecting the remotes of other workspaces.
    pub(crate) async fn primary_github_repository(
        &self,
        forge: &Forge,
        workspace: &WorkspaceId,
    ) -> Option<(ForgeHost, String)> {
        let repository = (self.inner.repositories)()
            .into_iter()
            .find(|repo| &repo.workspace_id == workspace)
            .or_else(|| {
                if self.own_client {
                    self.opened()
                        .iter()
                        .find(|repo| &repo.workspace_id == workspace)
                        .cloned()
                } else {
                    None
                }
            })?;
        let remotes =
            tokio::task::spawn_blocking(move || remotes::remotes(&repository.metadata_directory))
                .await
                .ok()?;
        for name in ["upstream", "origin"] {
            if let Some(remote) = remotes.iter().find(|remote| remote.name == name)
                && let Some(primary) = derived(forge, remote).await
            {
                return Some((primary.host, primary.scope));
            }
        }
        None
    }
}

/// The scope `remote` derives, where it names a repository on a Forge
/// Host turned on that Shaman reaches as GitHub.
async fn derived(forge: &Forge, remote: &remotes::Remote) -> Option<Derived> {
    let settings = forge.settings();
    let host = remote_forge_host(
        &remote.url,
        settings
            .hosts
            .iter()
            .map(|(host, config)| (host.as_str(), config)),
    )?;
    let config = settings.hosts.get(host.as_str());
    if config.is_some_and(|config| !config.enabled) {
        return None;
    }
    let recognised =
        host.is_github_cloud() || config.is_some() || forge.credential(&host, None).await.is_ok();
    if !recognised {
        return None;
    }
    Some(Derived {
        scope: repository_path(&remote.url)?,
        host,
        remote: remote.name.clone(),
    })
}

impl GitHubIssues {
    /// The Issue Scopes `repositories` derive, each Workspace's primary
    /// first, and whether each takes issues where GitHub said.
    pub(super) async fn derive_scopes(
        &self,
        repositories: &[WorkspaceRepository],
        priority: Priority,
    ) -> Vec<IssueScopeEntry> {
        // Each is a file read off the disk, which a mount gone quiet may hold
        // up for as long as it likes: never on the runtime's own threads.
        let directories = repositories
            .iter()
            .map(|repository| repository.metadata_directory.clone())
            .collect::<Vec<_>>();
        let read = tokio::task::spawn_blocking(move || {
            directories
                .iter()
                .map(|directory| remotes::remotes(directory))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut entries = Vec::new();
        for (repository, remotes) in repositories.iter().zip(read) {
            let named = |name: &str| remotes.iter().find(|remote| remote.name == name);
            let upstream = match named("upstream") {
                Some(remote) => derived(self.forge(), remote).await,
                None => None,
            };
            let origin = match named("origin") {
                Some(remote) => derived(self.forge(), remote).await,
                None => None,
            };
            let mut derived = Vec::new();
            match (upstream, origin) {
                (Some(upstream), Some(origin)) => {
                    let secondary = origin.host == upstream.host && origin.scope != upstream.scope;
                    derived.push((upstream, true));
                    if secondary {
                        derived.push((origin, false));
                    }
                }
                (Some(only), None) | (None, Some(only)) => derived.push((only, true)),
                (None, None) => {}
            }
            entries.extend(
                derived
                    .into_iter()
                    .map(|(derived, primary)| IssueScopeEntry {
                        scope: IssueScopeRef {
                            tracker: IssueTrackerKind::GitHub,
                            host: derived.host.as_str().to_owned(),
                            site: String::new(),
                            scope: derived.scope,
                            connection_id: None,
                        },
                        workspace_id: repository.workspace_id.clone(),
                        primary,
                        remote: Some(derived.remote),
                        issues_enabled: None,
                        writable: true,
                    }),
            );
        }
        let standings = join_all(
            entries
                .iter()
                .map(|entry| self.repository_standing(&entry.scope, priority)),
        )
        .await;
        for (entry, standing) in entries.iter_mut().zip(standings) {
            let Some(standing) = standing else {
                continue;
            };
            entry.issues_enabled = standing.issues_enabled;
            // A repository renamed since the remote was added still answers
            // to its old name, as it does to Git: the scope is the one it
            // goes by now, which is what its issues and every write of them
            // are judged by.
            if let Some(name) = standing.name {
                entry.scope.scope = name;
            }
        }
        // Two remotes of one Workspace may turn out to be one repository.
        let mut seen = HashSet::new();
        entries.retain(|entry| seen.insert((entry.workspace_id.clone(), entry.scope.clone())));
        entries
    }

    /// What `scope`'s repository goes by now and whether it takes issues, as
    /// GitHub says, batched with the others asked at once; none where it did
    /// not answer.
    async fn repository_standing(
        &self,
        scope: &IssueScopeRef,
        priority: Priority,
    ) -> Option<RepositoryStanding> {
        let (host, owner, name) = super::repository_of(scope).ok()?;
        let node = BatchNode::new(
            "repository(owner: $owner, name: $name) { nameWithOwner hasIssuesEnabled }",
        )
        .variable("owner", "String!", owner)
        .variable("name", "String!", name);
        let repository = self
            .forge()
            .batched(&host, priority, Self::policy(priority), node, None)
            .await
            .ok()?;
        Some(RepositoryStanding {
            name: repository["nameWithOwner"]
                .as_str()
                .filter(|name| {
                    name.split_once('/').is_some_and(|(owner, name)| {
                        is_repository_word(owner) && is_repository_word(name)
                    })
                })
                .map(str::to_ascii_lowercase),
            issues_enabled: repository["hasIssuesEnabled"].as_bool(),
        })
    }
}

/// What GitHub says of a repository a remote names.
struct RepositoryStanding {
    /// What it goes by now, `owner/name`.
    name: Option<String>,
    issues_enabled: Option<bool>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_names_its_repository_however_it_is_spelled() {
        for (url, expected) in [
            ("git@github.com:Acme/Widgets.git", Some("acme/widgets")),
            ("https://github.com/acme/widgets", Some("acme/widgets")),
            ("https://github.com/acme/widgets.git/", Some("acme/widgets")),
            (
                "ssh://git@github.com:22/acme/widgets.git",
                Some("acme/widgets"),
            ),
            (
                "https://ghe.example:8443/acme/widgets.git",
                Some("acme/widgets"),
            ),
            ("git@github.com:acme/widgets/extra.git", None),
            ("C:\\repos\\widgets", None),
            ("/srv/repos/widgets.git", None),
            ("https://github.com/acme", None),
        ] {
            assert_eq!(repository_path(url).as_deref(), expected, "{url}");
        }
    }

    #[test]
    fn an_issue_url_on_a_known_host_resolves_to_its_issue() {
        let hosts = [
            ForgeHost::github(),
            ForgeHost::parse("ghe.example:8443").unwrap(),
        ];
        let (issue, display) = resolve_url(
            "https://github.com/Acme/Widgets/issues/12#issuecomment-3",
            &hosts,
        )
        .unwrap();
        assert_eq!(issue.scope, "acme/widgets");
        assert_eq!(issue.key, "12");
        assert_eq!(display, "#12");
        assert!(resolve_url("https://ghe.example:8443/a/b/issues/7?x=1", &hosts).is_some());
        for url in [
            "https://github.com/acme/widgets/pull/12",
            "http://github.com/acme/widgets/issues/12",
            "https://evil.example/acme/widgets/issues/12",
            "https://github.com/acme/widgets/issues/twelve",
        ] {
            assert_eq!(resolve_url(url, &hosts), None, "{url}");
        }
    }
}
