//! Which credential speaks for the user on a Forge Host (ADR-0109), in four
//! steps: one a multi-step operation already verified and pinned; a
//! personal access token saved in Settings; the environment — `GH_TOKEN` or
//! `GITHUB_TOKEN` for GitHub's own hosts, and an enterprise token only for
//! the host `GH_HOST` names; and last `gh auth token`. A host none of these
//! recognise is never sent a credential at all.

use std::{collections::BTreeMap, fmt, sync::Arc};

use super::{
    ForgeEnvironment, ForgeError, ForgeHost, gh::GhCli, gh::GhFailure, tokens::SavedTokens,
};
use crate::{
    protocol::{ForgeAuthSource, ForgeErrorKind, ForgeHostConfig, ForgeSettings},
    redaction::Secret,
};

/// How a token is named in every cache and rate limit: its host and the
/// SHA-256 of the token, so none ever holds the token itself. Spelled
/// `<host>:<sha256(token)>`, but compared by its parts, so `ghe.corp:` names
/// nothing of `ghe.corp:8443`'s.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TokenScope {
    host: ForgeHost,
    digest: String,
}

impl TokenScope {
    pub fn of(host: &ForgeHost, token: &str) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
        Self {
            host: host.clone(),
            digest: digest
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
        }
    }

    pub fn host(&self) -> &ForgeHost {
        &self.host
    }
}

impl fmt::Display for TokenScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.host, self.digest)
    }
}

/// `<host>:<sha256(token)>`, as [`TokenScope`] spells it.
pub fn fingerprint(host: &ForgeHost, token: &str) -> String {
    TokenScope::of(host, token).to_string()
}

/// A credential that speaks for the user on one Forge Host. Its `Debug`
/// shows its host, source and fingerprint, never its token.
#[derive(Clone)]
pub struct ForgeCredential(Arc<Inner>);

struct Inner {
    host: ForgeHost,
    token: Secret,
    source: ForgeAuthSource,
    /// The environment variable the token was read from, where it was.
    variable: Option<&'static str>,
    scope: TokenScope,
    fingerprint: String,
}

impl ForgeCredential {
    pub(crate) fn new(host: ForgeHost, token: Secret, source: ForgeAuthSource) -> Self {
        let scope = TokenScope::of(&host, &token);
        Self(Arc::new(Inner {
            fingerprint: scope.to_string(),
            host,
            token,
            source,
            variable: None,
            scope,
        }))
    }

    /// A credential read from the environment variable `variable`.
    fn from_environment(host: ForgeHost, token: Secret, variable: &'static str) -> Self {
        let scope = TokenScope::of(&host, &token);
        Self(Arc::new(Inner {
            fingerprint: scope.to_string(),
            host,
            token,
            source: ForgeAuthSource::Environment,
            variable: Some(variable),
            scope,
        }))
    }

    pub fn host(&self) -> &ForgeHost {
        &self.0.host
    }

    pub fn source(&self) -> ForgeAuthSource {
        self.0.source
    }

    /// The environment variable the token was read from, where it was.
    pub fn environment_variable(&self) -> Option<&'static str> {
        self.0.variable
    }

    /// What names the credential in caches and rate limits.
    pub fn scope(&self) -> &TokenScope {
        &self.0.scope
    }

    /// `<host>:<sha256(token)>`.
    pub fn fingerprint(&self) -> &str {
        &self.0.fingerprint
    }

    pub(crate) fn token(&self) -> &str {
        &self.0.token
    }
}

impl fmt::Debug for ForgeCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ForgeCredential")
            .field("host", &self.0.host)
            .field("source", &self.0.source)
            .field("fingerprint", &self.0.fingerprint)
            .finish()
    }
}

/// What resolves a credential for a Forge Host.
pub(crate) struct Credentials {
    pub(crate) environment: ForgeEnvironment,
    pub(crate) saved: Arc<SavedTokens>,
    pub(crate) gh: Arc<GhCli>,
    /// The tokens the environment holds for any host, by the variable each is
    /// in: held from the start, so each is known for one wherever it is
    /// repeated, whether or not it was ever asked with.
    pub(crate) environment_tokens: BTreeMap<&'static str, Secret>,
}

/// The variables a token is read from, for GitHub's own hosts and for an
/// Enterprise Server: the first of each that is set is its host's.
const CLOUD_VARIABLES: [&str; 2] = ["GH_TOKEN", "GITHUB_TOKEN"];
const ENTERPRISE_VARIABLES: [&str; 2] = ["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"];

/// Every token `environment` holds.
pub(crate) fn tokens_of(environment: &ForgeEnvironment) -> BTreeMap<&'static str, Secret> {
    CLOUD_VARIABLES
        .into_iter()
        .chain(ENTERPRISE_VARIABLES)
        .filter_map(|name| {
            let token = environment.var(name)?.trim().to_owned();
            (!token.is_empty()).then(|| (name, Secret::new(token)))
        })
        .collect()
}

impl Credentials {
    /// The host `GH_HOST` names, where it names one.
    pub(crate) fn gh_host(&self) -> Option<ForgeHost> {
        self.environment
            .var("GH_HOST")
            .and_then(|host| ForgeHost::parse(&host))
    }

    /// Whether `host` is one a credential may be sent to without asking
    /// `gh` of it: one of GitHub's own, one Settings name or keep a token
    /// for, or the one `GH_HOST` names.
    pub(crate) fn recognised(&self, host: &ForgeHost, settings: &ForgeSettings) -> bool {
        host.is_github_cloud()
            || settings.hosts.contains_key(host.as_str())
            || self.saved.record(host).is_some()
            || self.gh_host().as_ref() == Some(host)
    }

    /// Every host [`Self::recognised`] is true of, but those of GitHub's own it
    /// takes for granted.
    pub(crate) fn recognised_hosts(&self, settings: &ForgeSettings) -> Vec<ForgeHost> {
        let mut hosts = settings
            .hosts
            .keys()
            .filter_map(|configured| ForgeHost::parse(configured))
            .collect::<Vec<_>>();
        for host in self.saved.hosts().into_iter().chain(self.gh_host()) {
            if !hosts.contains(&host) {
                hosts.push(host);
            }
        }
        hosts
    }

    /// Whether `gh` says it is logged in to `host`, as it last listed its
    /// accounts — asked now where that has lapsed, and remembered as `gh`'s
    /// answers are — so a host only `gh` knows activates with no
    /// configuration at all.
    pub(crate) async fn gh_knows(&self, host: &ForgeHost) -> bool {
        self.gh
            .accounts()
            .await
            .is_ok_and(|accounts| accounts.hosts.iter().any(|(known, _)| known == host))
    }

    /// The credential that speaks for the user on `host` now: `pinned`
    /// where one is, and otherwise the first of the steps that gives one.
    pub(crate) async fn resolve(
        &self,
        host: &ForgeHost,
        pinned: Option<&ForgeCredential>,
        settings: &ForgeSettings,
    ) -> Result<ForgeCredential, ForgeError> {
        if let Some(pinned) = pinned {
            return if pinned.host() == host {
                Ok(pinned.clone())
            } else {
                Err(ForgeError::new(
                    ForgeErrorKind::Unauthenticated,
                    format!(
                        "the credential pinned for {} is not {host}'s",
                        pinned.host()
                    ),
                ))
            };
        }
        let config = settings.hosts.get(host.as_str());
        if config.is_some_and(|config| !config.enabled) {
            return Err(ForgeError::new(
                ForgeErrorKind::HostDisabled,
                format!("{host} is turned off in this server's settings"),
            ));
        }
        if !self.recognised(host, settings) && !self.gh_knows(host).await {
            return Err(ForgeError::new(
                ForgeErrorKind::NotConfigured,
                format!("{host} is no forge host this server knows of"),
            ));
        }
        match self.saved.get(host).await {
            Ok(Some(saved)) => {
                return Ok(ForgeCredential::new(
                    host.clone(),
                    saved.token,
                    ForgeAuthSource::Settings,
                ));
            }
            Ok(None) => {}
            Err(unavailable) => {
                tracing::warn!("the token saved for {host} could not be read: {unavailable:#}");
            }
        }
        if let Some((variable, token)) = self.environment_token(host) {
            return Ok(ForgeCredential::from_environment(
                host.clone(),
                token,
                variable,
            ));
        }
        let user = config.and_then(|config: &ForgeHostConfig| config.preferred_user.as_deref());
        let mut answer = self.gh.token(host, user).await;
        if user.is_some() && answer == Err(GhFailure::NotSignedIn) {
            answer = self.gh.token(host, None).await;
        }
        match answer {
            Ok(token) => Ok(ForgeCredential::new(
                host.clone(),
                token,
                ForgeAuthSource::GhCli,
            )),
            Err(failure) => Err(ForgeError::new(
                ForgeErrorKind::NotConfigured,
                match failure {
                    GhFailure::Missing => format!(
                        "no token is saved or set for {host}, and the GitHub CLI is not installed"
                    ),
                    GhFailure::NotSignedIn => format!(
                        "no token is saved or set for {host}, and the GitHub CLI is not logged in \
                         to it"
                    ),
                    GhFailure::TimedOut => format!(
                        "no token is saved or set for {host}, and the GitHub CLI did not answer \
                         in time"
                    ),
                    GhFailure::Failed(why) => format!(
                        "no token is saved or set for {host}, and the GitHub CLI failed: {why}"
                    ),
                },
            )),
        }
    }

    /// The token the environment holds for `host`: `GH_TOKEN`, then
    /// `GITHUB_TOKEN`, for GitHub's own hosts; `GH_ENTERPRISE_TOKEN`, then
    /// `GITHUB_ENTERPRISE_TOKEN`, only for the host `GH_HOST` names, so no
    /// remote's host can draw an enterprise token to itself.
    fn environment_token(&self, host: &ForgeHost) -> Option<(&'static str, Secret)> {
        let names: &[&'static str] = if host.is_github_cloud() {
            &CLOUD_VARIABLES
        } else if self.gh_host().as_ref() == Some(host) {
            &ENTERPRISE_VARIABLES
        } else {
            &[]
        };
        names.iter().find_map(|name| {
            let token = self.environment_tokens.get(name)?;
            Some((*name, token.clone()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_names_the_host_and_hashes_the_token() {
        let host = ForgeHost::github();
        let fingerprint = fingerprint(&host, "ghp_secret");
        assert!(fingerprint.starts_with("github.com:"));
        assert_eq!(fingerprint.len(), "github.com:".len() + 64);
        assert!(!fingerprint.contains("ghp_secret"));
        let credential = ForgeCredential::new(
            host,
            Secret::new("ghp_secret".to_owned()),
            ForgeAuthSource::Environment,
        );
        assert!(!format!("{credential:?}").contains("ghp_secret"));
    }
}
