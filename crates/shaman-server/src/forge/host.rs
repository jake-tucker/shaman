//! Forge Hosts by name: which names are hosts at all, where a host's API is
//! reached, and which host a Git remote names (ADR-0109).

use std::fmt;

use crate::protocol::{ForgeHostConfig, RemoteUrl, forge_host_name};

/// The name of a Forge Host: a bare host name, lower-cased, and perhaps a
/// port, as [`forge_host_name`] admits it. Nothing else is ever made into
/// one, so a URL built from it points at that host alone.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForgeHost(String);

/// `github.com`, the Forge Host Shaman knows without being told of it.
pub const GITHUB_DOT_COM: &str = "github.com";

impl ForgeHost {
    /// `text` as a Forge Host's name, where it is a bare host name.
    pub fn parse(text: &str) -> Option<Self> {
        forge_host_name(text).map(Self)
    }

    /// `github.com`.
    pub fn github() -> Self {
        Self(GITHUB_DOT_COM.to_owned())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the host is `github.com` or one of GitHub Enterprise Cloud's
    /// with data residency, `*.ghe.com`: a host GitHub runs, whose API is on
    /// an `api.` host of its own and which `GH_TOKEN` and `GITHUB_TOKEN`
    /// speak for.
    pub fn is_github_cloud(&self) -> bool {
        self.0 == GITHUB_DOT_COM || self.0.ends_with(".ghe.com")
    }

    /// Where the host's REST and GraphQL APIs are reached.
    pub fn endpoints(&self) -> ApiEndpoints {
        if self.0 == GITHUB_DOT_COM {
            ApiEndpoints {
                rest: "https://api.github.com".to_owned(),
                graphql: "https://api.github.com/graphql".to_owned(),
            }
        } else if self.0.ends_with(".ghe.com") {
            ApiEndpoints {
                rest: format!("https://api.{}", self.0),
                graphql: format!("https://api.{}/graphql", self.0),
            }
        } else {
            ApiEndpoints {
                rest: format!("https://{}/api/v3", self.0),
                graphql: format!("https://{}/api/graphql", self.0),
            }
        }
    }
}

impl fmt::Display for ForgeHost {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Where a Forge Host's APIs are reached, each an `https` URL with no
/// trailing slash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiEndpoints {
    pub rest: String,
    pub graphql: String,
}

/// The Forge Host a Git remote's URL names, where it names one: an SSH
/// remote's alias rewritten to the host it stands for — a one-label alias
/// with `github` in it, or `github.com-<name>`, stands for `github.com`, and
/// one a host's `sshAliases` names for that host — and any other remote's host
/// as it is. An HTTPS remote, and a host of more than one label, is never
/// rewritten, so a remote can never send `github.com`'s credentials elsewhere.
pub fn remote_forge_host<'a>(
    remote: &str,
    configured: impl IntoIterator<Item = (&'a str, &'a ForgeHostConfig)> + Clone,
) -> Option<ForgeHost> {
    let remote = RemoteUrl::parse(remote)?;
    if remote.ssh {
        let alias = remote.host.to_ascii_lowercase();
        for (forge_host, config) in configured.clone() {
            if config
                .ssh_aliases
                .iter()
                .any(|named| named.eq_ignore_ascii_case(&alias))
            {
                return ForgeHost::parse(forge_host);
            }
        }
        let one_label = !alias.contains('.');
        let github_alias = (one_label && alias.contains("github"))
            || alias
                .strip_prefix("github.com-")
                .is_some_and(|name| !name.is_empty() && !name.contains('.'));
        if github_alias {
            return Some(ForgeHost::github());
        }
    }
    match remote.port {
        // An SSH remote's port is SSH's, never the API's.
        Some(port) if !remote.ssh => ForgeHost::parse(&format!("{}:{port}", remote.host)),
        _ => ForgeHost::parse(remote.host),
    }
}

/// The repository, `owner/name` lower-cased, a remote's `url` names: an
/// HTTPS or SSH URL, or scp-like `[user@]host:owner/name`, `.git` or not.
pub fn repository_path(url: &str) -> Option<String> {
    let path = RemoteUrl::parse(url)?.path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    (is_repository_word(owner) && is_repository_word(name))
        .then(|| format!("{owner}/{name}").to_ascii_lowercase())
}

/// Whether `word` may stand in a repository's `owner/name` as GitHub allows
/// either: letters, digits, `-`, `_` and `.`.
pub(crate) fn is_repository_word(word: &str) -> bool {
    !word.is_empty()
        && word != "."
        && word != ".."
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_github_host_is_reached_where_github_serves_its_api() {
        let endpoints = |host: &str| ForgeHost::parse(host).unwrap().endpoints();
        assert_eq!(
            endpoints("github.com"),
            ApiEndpoints {
                rest: "https://api.github.com".into(),
                graphql: "https://api.github.com/graphql".into(),
            }
        );
        assert_eq!(
            endpoints("Acme.GHE.com"),
            ApiEndpoints {
                rest: "https://api.acme.ghe.com".into(),
                graphql: "https://api.acme.ghe.com/graphql".into(),
            }
        );
        assert_eq!(
            endpoints("ghe.corp.example:8443"),
            ApiEndpoints {
                rest: "https://ghe.corp.example:8443/api/v3".into(),
                graphql: "https://ghe.corp.example:8443/api/graphql".into(),
            }
        );
        assert!(ForgeHost::parse("acme.ghe.com").unwrap().is_github_cloud());
        assert!(
            !ForgeHost::parse("ghe.corp.example")
                .unwrap()
                .is_github_cloud()
        );
        assert!(!ForgeHost::parse("evil-ghe.com").unwrap().is_github_cloud());
        assert_eq!(ForgeHost::parse("https://api.github.com"), None);
    }

    #[test]
    fn an_ssh_alias_is_rewritten_and_nothing_else_is() {
        let work = ForgeHostConfig {
            ssh_aliases: vec!["corp".into()],
            ..ForgeHostConfig::default()
        };
        let configured = [("ghe.corp.example", &work)];
        let host = |remote: &str| {
            remote_forge_host(
                remote,
                configured.iter().map(|(host, config)| (*host, *config)),
            )
            .map(|host| host.as_str().to_owned())
        };
        for (remote, expected) in [
            ("git@github.com:o/r.git", "github.com"),
            ("git@github-work:o/r.git", "github.com"),
            ("git@my-github:o/r.git", "github.com"),
            ("github.com-personal:o/r", "github.com"),
            ("ssh://git@github-work/o/r.git", "github.com"),
            ("ssh://git@github.com:22/o/r.git", "github.com"),
            ("git@corp:o/r.git", "ghe.corp.example"),
            ("ssh://git@CORP/o/r", "ghe.corp.example"),
            ("https://github.com/o/r.git", "github.com"),
            ("https://ghe.corp.example:8443/o/r", "ghe.corp.example:8443"),
            // Neither an HTTPS host nor a dotted one is ever an alias.
            ("https://github-work/o/r", "github-work"),
            ("https://corp/o/r", "corp"),
            ("git@github.evil.example:o/r", "github.evil.example"),
            ("git@github.com-a.b:o/r", "github.com-a.b"),
            ("git@gitlab.com:o/r", "gitlab.com"),
        ] {
            assert_eq!(host(remote).as_deref(), Some(expected), "{remote}");
        }
        for remote in [
            "/srv/repos/r.git",
            "file:///srv/r.git",
            "C:\\repos\\r",
            "o/r",
        ] {
            assert_eq!(host(remote), None, "{remote}");
        }
    }
}
