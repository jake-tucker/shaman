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

use futures_util::future::join_all;
use reqwest::Url;
use serde_json::Value;

use super::{GitHubIssues, search::is_repository_word};
use crate::{
    forge::{BatchNode, ForgeHost, Priority, remote_forge_host},
    issues::{WorkspaceRepository, remotes},
    protocol::{IssueRef, IssueScopeEntry, IssueScopeRef, IssueTrackerKind},
};

/// The repository, `owner/name` lower-cased, a remote's `url` names: an
/// HTTPS or SSH URL, or scp-like `[user@]host:owner/name`, `.git` or not.
pub fn repository_path(url: &str) -> Option<String> {
    let url = url.trim();
    let path = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?.1
    } else {
        let (host, path) = url.split_once(':')?;
        if host.contains('/') || host.contains('\\') || host.len() == 1 {
            return None;
        }
        path
    };
    let path = path.split(['?', '#']).next()?.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    (is_repository_word(owner) && is_repository_word(name))
        .then(|| format!("{owner}/{name}").to_ascii_lowercase())
}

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

impl GitHubIssues {
    /// The hosts whose issues this tracker recognises: `github.com`, and
    /// every host the Forge Settings name and leave on.
    pub(super) fn known_hosts(&self) -> Vec<ForgeHost> {
        let settings = self.forge().settings();
        let mut hosts = vec![ForgeHost::github()];
        for (name, config) in &settings.hosts {
            if let Some(host) = ForgeHost::parse(name)
                && !hosts.contains(&host)
            {
                if config.enabled {
                    hosts.push(host);
                } else if host == ForgeHost::github() {
                    hosts.retain(|known| *known != host);
                }
            }
        }
        hosts
    }

    /// The scope `remote` derives, where it names a repository on a Forge
    /// Host turned on that Shaman reaches as GitHub.
    async fn derived(&self, remote: &remotes::Remote) -> Option<Derived> {
        let settings = self.forge().settings();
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
        let recognised = host.is_github_cloud()
            || config.is_some()
            || self.forge().credential(&host, None).await.is_ok();
        if !recognised {
            return None;
        }
        Some(Derived {
            scope: repository_path(&remote.url)?,
            host,
            remote: remote.name.clone(),
        })
    }

    /// The Issue Scopes `repositories` derive, each Workspace's primary
    /// first, and whether each takes issues where GitHub said.
    pub(super) async fn derive_scopes(
        &self,
        repositories: &[WorkspaceRepository],
        priority: Priority,
    ) -> Vec<IssueScopeEntry> {
        let mut entries = Vec::new();
        for repository in repositories {
            let remotes = remotes::remotes(&repository.metadata_directory);
            let named = |name: &str| remotes.iter().find(|remote| remote.name == name);
            let upstream = match named("upstream") {
                Some(remote) => self.derived(remote).await,
                None => None,
            };
            let origin = match named("origin") {
                Some(remote) => self.derived(remote).await,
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
        let enabled = join_all(
            entries
                .iter()
                .map(|entry| self.issues_enabled(&entry.scope, priority)),
        )
        .await;
        for (entry, enabled) in entries.iter_mut().zip(enabled) {
            entry.issues_enabled = enabled;
        }
        entries
    }

    /// Whether `scope` takes issues, as GitHub says, batched with the
    /// others asked at once; none where it did not say.
    async fn issues_enabled(&self, scope: &IssueScopeRef, priority: Priority) -> Option<bool> {
        let (host, owner, name) = super::repository_of(scope).ok()?;
        let node = BatchNode::new("repository(owner: $owner, name: $name) { hasIssuesEnabled }")
            .variable("owner", "String!", owner)
            .variable("name", "String!", name);
        self.forge()
            .batched(&host, priority, Self::policy(priority), node, None)
            .await
            .ok()
            .as_ref()
            .and_then(|repository: &Value| repository["hasIssuesEnabled"].as_bool())
    }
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
