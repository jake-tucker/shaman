//! What a Server says of its Forge Hosts (ADR-0109): which GitHub hosts it
//! reaches and how each stands, as a Peer may read it over a Pairing, and as
//! its own Clients administer them.
//!
//! A Forge Host is reached by the Server that owns it, with that Server's own
//! credentials, so what crosses a Pairing is redacted to whether a host is
//! enabled and authenticated, as whom, and until when it is paused for its
//! rate limit. How a host is authenticated — from where, kept in which store,
//! its token's hint — is the Server's administration, answered only to its own
//! Clients, and no token is ever answered at all.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::SessionTimestamp;

/// The route a Server answers its Forge Hosts' redacted standing on.
pub const FORGE_STATUS_PATH: &str = "/v1/forge/status";
/// The route a Server proxies an image a Forge serves through, fetched with
/// its own credentials (ADR-0109).
pub const FORGE_MEDIA_PATH: &str = "/v1/forge/media";
/// The most of an image `GET /v1/forge/media` passes on.
pub const FORGE_MEDIA_BYTES: usize = 10 * 1024 * 1024;
/// Where a Server's own Clients administer its Forge Hosts: each host's
/// configuration, its saved personal access token, and its diagnostics. Never
/// asked over a Pairing.
pub const FORGE_HOSTS_PATH: &str = "/v1/forge/hosts";

/// `text` as the bare name of a Forge Host — lower-cased, trimmed — where it
/// is one: DNS labels of letters, digits and inner hyphens, joined by dots,
/// and perhaps a port. Nothing else passes, no scheme, path, user or space,
/// so a URL built from it can never point a credential anywhere but that
/// host (ADR-0109). A port is spelled one way, as a URL spells it: without
/// leading zeros, and left out where it is HTTPS's own, 443.
pub fn forge_host_name(text: &str) -> Option<String> {
    let host = text.trim().to_ascii_lowercase();
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host.as_str(), None),
    };
    let label = |label: &str| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
            && bytes[0] != b'-'
            && bytes[bytes.len() - 1] != b'-'
    };
    if !name.split('.').all(label) {
        return None;
    }
    match port {
        None => Some(name.to_owned()),
        Some(port) => {
            if !(1..=5).contains(&port.len()) || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            match port.parse::<u16>().ok()? {
                0 => None,
                443 => Some(name.to_owned()),
                port => Some(format!("{name}:{port}")),
            }
        }
    }
}

/// Which Forge a Forge Host is an instance of.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
pub enum ForgeKind {
    /// GitHub: `github.com`, a `*.ghe.com` host, or a GitHub Enterprise Server.
    #[serde(rename = "github")]
    GitHub,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other, rename = "unknown")]
    Unknown,
}

/// Why a Forge Host could not do what was asked of it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ForgeErrorKind {
    /// No credential speaks for the user on the host, or the host is none
    /// this Server recognises as a Forge Host.
    NotConfigured,
    /// The host is turned off in this Server's Settings.
    HostDisabled,
    /// The host refused the credential that spoke for the user: revoked,
    /// expired, or never valid.
    Unauthenticated,
    /// The credential is good, but may not do or see what was asked.
    Forbidden,
    /// The host's rate limit is spent, or it asked to be left alone for a
    /// while: nothing is asked of it again until `retry_at`, where known.
    /// `secondary` where the host limited how fast or how much at once
    /// rather than how many in its hour.
    RateLimited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at: Option<SessionTimestamp>,
        #[serde(default)]
        secondary: bool,
    },
    /// The host has no such thing, or does not show it to this credential.
    NotFound,
    /// The host does not offer what was asked: an older GitHub Enterprise
    /// Server, say.
    UnsupportedHostFeature,
    /// The host did not answer, or answered with a failure of its own.
    UpstreamUnavailable,
    /// A kind this build does not know, from a side newer than it.
    #[serde(other)]
    Unknown,
}

impl ForgeErrorKind {
    /// What the kind means, in a few words a sentence can end with.
    pub fn words(self) -> &'static str {
        match self {
            Self::NotConfigured => "no credential is configured for it",
            Self::HostDisabled => "it is turned off in this server's settings",
            Self::Unauthenticated => "it refused the credential",
            Self::Forbidden => "the credential may not do that there",
            Self::RateLimited { .. } => "its rate limit is spent for now",
            Self::NotFound => "it has no such thing, or does not show it",
            Self::UnsupportedHostFeature => "it does not offer that",
            Self::UpstreamUnavailable => "it did not answer",
            Self::Unknown => "of a reason this build does not know",
        }
    }
}

/// A [`ForgeErrorKind`] this reader reads: one it does not know reads as
/// [`ForgeErrorKind::Unknown`], and one it cannot read at all as none, so the
/// error it stands in is still read (ADR-0078).
pub(crate) fn readable_forge_error<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<ForgeErrorKind>>, D::Error> {
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?
        .and_then(|kind| serde_json::from_value(kind).ok())
        .map(Box::new))
}

/// How one Forge Host stands, as anyone the Server answers may read it: a
/// Peer as much as its own Client. It names no credential, nor where one
/// came from.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ForgeHostStatus {
    pub kind: ForgeKind,
    /// The host's name, as `github.com`, lower-cased.
    pub host: String,
    /// Whether the Server's Settings leave it on.
    pub enabled: bool,
    /// Whether a credential the host accepts speaks for the user there.
    pub authenticated: bool,
    /// Whom that credential speaks for, where the host said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_login: Option<String>,
    /// Until when the Server asks nothing more of the host than its user
    /// does, its rate limit spent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limited_until: Option<SessionTimestamp>,
}

/// What `GET /v1/forge/status` answers: every Forge Host the Server knows of,
/// each as [`ForgeHostStatus`] says.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ForgeStatus {
    pub hosts: Vec<ForgeHostStatus>,
}

/// What `GET /v1/forge/media` is asked: the image's URL as the Forge wrote
/// it, and the repository whose issue or pull request names it, where known,
/// so an image an organisation keeps behind single sign-on can be reached.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ForgeMediaQuery {
    pub url: String,
    /// `owner/name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
}

/// What a Server's Settings say of one Forge Host, kept in `shaman.jsonc`
/// under `forge.hosts`, keyed by the host's name. No credential is kept here.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForgeHostConfig {
    /// Whether Shaman reaches the host at all. On unless turned off.
    #[serde(default = "on", skip_serializing_if = "is_on")]
    pub enabled: bool,
    /// The account `gh` is asked for a token of on the host, where `gh` is
    /// logged in to more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_user: Option<String>,
    /// The SSH host aliases a remote names the host by — `Host` entries of
    /// an SSH configuration — beside the ones Shaman recognises itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ssh_aliases: Vec<String>,
}

impl Default for ForgeHostConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            preferred_user: None,
            ssh_aliases: Vec::new(),
        }
    }
}

impl ForgeHostConfig {
    /// The configuration as it is kept: its account trimmed and its SSH
    /// aliases lower-cased, or why it is none a host may have — an alias
    /// that is no bare host name, or an account of nothing but space. What
    /// a Config Document pins and what a Client puts are judged alike.
    pub fn normalized(mut self) -> Result<Self, &'static str> {
        if let Some(user) = &self.preferred_user {
            let user = user.trim();
            if user.is_empty() {
                return Err("a preferred user is an account's login, not blank");
            }
            self.preferred_user = Some(user.to_owned());
        }
        self.ssh_aliases = self
            .ssh_aliases
            .iter()
            .map(|alias| forge_host_name(alias))
            .collect::<Option<Vec<_>>>()
            .ok_or("an SSH alias is a host name, with no user, port or path")?;
        if self.ssh_aliases.iter().any(|alias| alias.contains(':')) {
            return Err("an SSH alias is a host name, with no user, port or path");
        }
        Ok(self)
    }
}

fn on() -> bool {
    true
}

fn is_on(enabled: &bool) -> bool {
    *enabled
}

/// The Forge Settings: each Forge Host's configuration, by its name.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ForgeSettings {
    pub hosts: BTreeMap<String, ForgeHostConfig>,
}

// What follows is administration, which only a Server's own Clients ask
// and which no Pairing carries: like the loopback wire, it is read as
// strictly as it is written, a Client and its Server matching exactly.

/// Where the credential a Forge Host is reached with came from.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeAuthSource {
    /// A personal access token saved in this Server's Settings.
    Settings,
    /// `GH_TOKEN`, `GITHUB_TOKEN`, or their enterprise counterparts in the
    /// Server's environment.
    Environment,
    /// `gh auth token`, from the GitHub CLI's own login.
    GhCli,
}

/// Where a saved personal access token is kept.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeStorageTier {
    /// The platform credential store: the login keychain, Credential
    /// Manager, or the Secret Service.
    Keychain,
    /// A file only the user may read, under the Server's data directory,
    /// where the platform credential store did not answer.
    PrivateFile,
}

/// How one Forge Host stands, as its Server's own Client administers it:
/// all [`ForgeHostStatus`] says, and how it is configured and authenticated.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeHostDiagnostics {
    #[serde(flatten)]
    pub status: ForgeHostStatus,
    /// Whether `shaman.jsonc` names the host.
    pub configured: bool,
    /// Whether Shaman finds the host for itself — `github.com`, the host
    /// `GH_HOST` names, or one `gh` is signed in to — so it stays listed
    /// whatever Settings say, and removing it from them would not take it
    /// away.
    pub discovered: bool,
    pub config: ForgeHostConfig,
    /// Where the credential in use came from, where one is.
    pub auth_source: Option<ForgeAuthSource>,
    /// The variable of the Server's environment the credential in use was
    /// read from — `GH_TOKEN`, say — where it came from there.
    pub environment_variable: Option<String>,
    /// Whether a personal access token is saved for the host, and where it
    /// is kept.
    pub saved_token: Option<ForgeSavedToken>,
    /// Why the host cannot be used as things stand, where it cannot.
    pub problem: Option<ForgeErrorKind>,
}

/// A personal access token saved for a Forge Host, as its Server's own
/// Client is told of it: never the token, only enough to recognise it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeSavedToken {
    /// The token's first and last few characters, the rest masked.
    pub hint: String,
    pub storage_tier: ForgeStorageTier,
    /// Whom the host said the token speaks for as it was saved.
    pub login: Option<String>,
}

/// How the GitHub CLI stands on the Server's machine, as far as Shaman has
/// had reason to ask it.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct GhDiagnostics {
    /// Whether `gh` was found to run.
    pub installed: bool,
    /// The version it says it is.
    pub version: Option<String>,
    /// Whether it is older than the first that lists its accounts as JSON,
    /// so only the hosts Shaman knows of already are asked of it.
    pub upgrade_suggested: bool,
}

/// What `GET /v1/forge/hosts` answers a Server's own Client.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeAdministration {
    pub hosts: Vec<ForgeHostDiagnostics>,
    pub gh: GhDiagnostics,
}

/// A personal access token, as a Server's own Client hands it to be checked
/// or saved. Never written to a log: its `Debug` shows nothing of it.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeTokenRequest {
    pub token: String,
}

impl zeroize::Zeroize for ForgeTokenRequest {
    fn zeroize(&mut self) {
        self.token.zeroize();
    }
}

impl std::fmt::Debug for ForgeTokenRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ForgeTokenRequest")
            .field("token", &"<redacted>")
            .finish()
    }
}

/// What a check of a personal access token answers: whom the host says it
/// speaks for.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ForgeTokenCheck {
    pub login: String,
}

/// The first and last few characters of `token`, the rest masked: enough
/// for its user to recognise it by, never enough to use it.
pub fn token_hint(token: &str) -> String {
    let characters = token.chars().collect::<Vec<_>>();
    if characters.len() <= 12 {
        return "…".to_owned();
    }
    // A GitHub token begins by saying what kind it is, which says nothing
    // of the token; any other shows as little.
    let head = ["github_pat_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_"]
        .into_iter()
        .find(|kind| token.starts_with(kind))
        .map_or_else(|| characters[..4].iter().collect(), str::to_owned);
    let tail = characters[characters.len() - 4..]
        .iter()
        .collect::<String>();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_or_error_this_build_does_not_know_reads_as_unknown() {
        assert_eq!(
            serde_json::from_str::<ForgeKind>("\"gitlab\"").unwrap(),
            ForgeKind::Unknown
        );
        assert_eq!(
            serde_json::to_string(&ForgeKind::GitHub).unwrap(),
            "\"github\""
        );
        assert_eq!(
            serde_json::from_str::<ForgeErrorKind>(r#"{"kind":"quota_moved","x":1}"#).unwrap(),
            ForgeErrorKind::Unknown
        );
        let limited = ForgeErrorKind::RateLimited {
            retry_at: Some(SessionTimestamp(5)),
            secondary: true,
        };
        let spelled = serde_json::to_value(limited).unwrap();
        assert_eq!(
            spelled,
            serde_json::json!({"kind": "rate_limited", "retry_at": 5, "secondary": true})
        );
        assert_eq!(
            serde_json::from_value::<ForgeErrorKind>(spelled).unwrap(),
            limited
        );
    }

    #[test]
    fn a_host_config_is_spelled_as_a_config_document_writes_it() {
        let config: ForgeHostConfig =
            serde_json::from_str(r#"{"preferredUser":"octocat","sshAliases":["work"]}"#).unwrap();
        assert!(config.enabled);
        assert_eq!(config.preferred_user.as_deref(), Some("octocat"));
        assert_eq!(config.ssh_aliases, ["work"]);
        assert_eq!(
            serde_json::to_value(ForgeHostConfig::default()).unwrap(),
            serde_json::json!({})
        );
        assert!(serde_json::from_str::<ForgeHostConfig>(r#"{"token":"ghp_x"}"#).is_err());
    }

    #[test]
    fn only_a_bare_host_name_is_a_forge_host() {
        for (text, host) in [
            ("github.com", "github.com"),
            (" GitHub.COM ", "github.com"),
            ("acme.ghe.com", "acme.ghe.com"),
            ("ghe.corp.example:8443", "ghe.corp.example:8443"),
            ("ghe.corp.example:08443", "ghe.corp.example:8443"),
            ("ghe.corp.example:443", "ghe.corp.example"),
            ("ghe.corp.example:00443", "ghe.corp.example"),
            ("localhost", "localhost"),
            ("a-b.c1", "a-b.c1"),
        ] {
            assert_eq!(forge_host_name(text).as_deref(), Some(host), "{text}");
        }
        for text in [
            "",
            "https://github.com",
            "github.com/owner",
            "user@github.com",
            "github.com?x=1",
            "github.com#x",
            "-github.com",
            "github-.com",
            "github..com",
            ".github.com",
            "github.com.",
            "git hub.com",
            "github.com:",
            "github.com:123456",
            "github.com:65536",
            "github.com:0",
            "github.com:80:80",
            "gïthub.com",
            "[::1]",
        ] {
            assert_eq!(forge_host_name(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_host_config_is_judged_and_normalized_one_way() {
        let config = |user: Option<&str>, aliases: &[&str]| ForgeHostConfig {
            enabled: true,
            preferred_user: user.map(str::to_owned),
            ssh_aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
        };
        assert_eq!(
            config(Some("  octocat "), &["GH-Work"]).normalized(),
            Ok(config(Some("octocat"), &["gh-work"]))
        );
        assert!(config(Some("  "), &[]).normalized().is_err());
        assert!(config(None, &["git@gh-work"]).normalized().is_err());
        assert!(config(None, &["gh-work:22"]).normalized().is_err());
    }

    #[test]
    fn a_token_hint_shows_too_little_to_use() {
        assert_eq!(
            token_hint("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            "ghp_…6789"
        );
        assert_eq!(
            token_hint("github_pat_11AAAAAAA0123456789abcdefgh"),
            "github_pat_…efgh"
        );
        assert_eq!(token_hint("short"), "…");
        assert!(
            !format!(
                "{:?}",
                ForgeTokenRequest {
                    token: "ghp_secret".into()
                }
            )
            .contains("ghp_secret")
        );
    }
}
