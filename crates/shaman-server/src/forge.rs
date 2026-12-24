//! The Forges a Server reaches on its user's behalf — GitHub first, on
//! `github.com`, `*.ghe.com` and GitHub Enterprise Server hosts (ADR-0109).
//!
//! Every API call goes over direct HTTP ([`Forge::call`]), with the
//! credential the four steps of [`credentials`] resolve for its host, within
//! one budget of [`transport::API_SLOTS`] requests at once and each host's
//! rate limits ([`rate_limit`]), revalidated with `If-None-Match` where asked,
//! and batched as aliased GraphQL where many nodes are read at once
//! ([`batch`]). Reads a caller keeps are kept in memory alone ([`cache`]).
//! `gh` is asked only for the tokens it keeps, and only once needed ([`gh`]).
//! Each Server owns its Forge Hosts: what it tells a Peer of them is
//! redacted ([`Forge::status`]), and their administration is its own
//! Clients' alone ([`Forge::administration`]).

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::sync::{OnceCell, Semaphore};
use zeroize::Zeroizing;

pub mod batch;
mod branch_pattern;
pub mod branch_status;
pub mod cache;
pub(crate) mod ci;
mod credentials;
pub(crate) mod gh;
mod held;
pub mod host;
pub(crate) mod hygiene;
pub(crate) mod media;
pub(crate) mod pr_watch;
pub(crate) mod pull_request_reading;
pub(crate) mod pull_request_writes;
pub mod pull_requests;
pub mod rate_limit;
pub(crate) mod references;
mod tokens;
pub mod transport;
pub(crate) mod workflows;

pub use batch::{BatchNode, BatchPolicy};
pub use branch_status::{BranchKey, BranchStatusTimings, BranchStatuses};
pub use cache::{Cached, ReadCache};
pub use credentials::{ForgeCredential, TokenScope, fingerprint};
pub use gh::GH_PROCESS_CONCURRENCY;
pub(crate) use host::is_repository_word;
pub use host::{ForgeHost, remote_forge_host, repository_path};
pub use media::{MEDIA_BYTES, MediaAnswer, MediaFailure};
pub use pr_watch::PullRequestWatchTimings;
pub(crate) use pull_request_writes::BranchGuard;
pub use pull_requests::{
    OpenedPullRequest, PullRequestDetail, PullRequestReference, PullRequestToOpen,
    parse_pull_request_reference,
};
pub use rate_limit::{Priority, RESERVE_RATIO};
pub use transport::{API_SLOTS, ApiAnswer, ApiRequest, FRESHNESS_CEILING};

use crate::{
    clock::ServerClock,
    protocol::{
        ForgeAdministration, ForgeErrorKind, ForgeHostConfig, ForgeHostDiagnostics,
        ForgeHostStatus, ForgeKind, ForgeSavedToken, ForgeSettings, ForgeStatus, GhDiagnostics,
        SessionTimestamp,
    },
    redaction::Secret,
};

/// Why a Forge Host could not do what was asked of it: its kind, and a
/// sentence a person can read, which names no token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeError {
    pub kind: ForgeErrorKind,
    pub message: String,
}

impl ForgeError {
    pub fn new(kind: ForgeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for ForgeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ForgeError {}

/// Where a Server reads the variables a credential may come from.
#[derive(Clone, Debug, Default)]
pub enum ForgeEnvironment {
    /// The Server's own environment, its tokens read as it starts.
    #[default]
    Process,
    /// These variables alone, as a test fixes them.
    Fixed(Arc<BTreeMap<String, String>>),
}

impl ForgeEnvironment {
    pub(crate) fn var(&self, name: &str) -> Option<String> {
        match self {
            Self::Process => std::env::var(name).ok(),
            Self::Fixed(fixed) => fixed.get(name).cloned(),
        }
    }
}

/// How long a Server waits on what it asks of a Forge and remembers what it
/// was told, each injectable so a test sees them pass in milliseconds.
#[derive(Clone, Debug)]
pub struct ForgeTimings {
    /// How long an API request may take, its whole answer read.
    pub request_timeout: Duration,
    /// How long a request for a diff or a log may take.
    pub long_request_timeout: Duration,
    /// How long `gh` may take to answer.
    pub gh_timeout: Duration,
    /// How long a token `gh` gave is used before it is asked again.
    pub gh_token_ttl: Duration,
    /// How long `gh` missing or logged out is believed.
    pub gh_missing_ttl: Duration,
    /// The shortest and longest a host is paused for its rate limit where it
    /// does not say for how long.
    pub pause_shortest: Duration,
    pub pause_longest: Duration,
    /// How long an answer kept to revalidate is kept since it was last used.
    pub etag_ttl: Duration,
    /// How long whom a token speaks for is remembered.
    pub viewer_ttl: Duration,
    /// How long a signed URL GitHub gave for an image behind single sign-on
    /// is used, short of the five minutes it is good for.
    pub signed_url_ttl: Duration,
    /// How long the platform credential store may take to answer.
    pub secret_store_timeout: Duration,
}

impl Default for ForgeTimings {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(30),
            long_request_timeout: Duration::from_secs(60),
            gh_timeout: Duration::from_secs(10),
            gh_token_ttl: Duration::from_secs(5 * 60),
            gh_missing_ttl: Duration::from_secs(10),
            pause_shortest: Duration::from_secs(30),
            pause_longest: Duration::from_secs(15 * 60),
            etag_ttl: Duration::from_secs(60 * 60),
            viewer_ttl: Duration::from_secs(10 * 60),
            signed_url_ttl: Duration::from_secs(4 * 60),
            secret_store_timeout: Duration::from_secs(10),
        }
    }
}

/// Where a Server's Forge Hosts are reached and how long it waits on them:
/// all injectable, so a test stands a fake GitHub and a fake `gh` in for the
/// real ones.
#[derive(Clone, Debug, Default)]
pub struct ForgeAccess {
    /// The origin each host — `api.github.com`, `raw.githubusercontent.com`
    /// — is reached at in place of its own, where a test stands one in.
    origins: BTreeMap<String, String>,
    loopback_fixtures: bool,
    gh_program: Option<PathBuf>,
    environment: ForgeEnvironment,
    user_runtime_dir: Option<PathBuf>,
    pub timings: ForgeTimings,
}

impl ForgeAccess {
    /// Reaches `host` — an authority, `host[:port]`, as a URL names it — at
    /// `origin`, `scheme://host:port`, in its place.
    pub fn with_origin(mut self, host: &str, origin: &str) -> Self {
        self.origins.insert(
            host.to_ascii_lowercase(),
            origin.trim_end_matches('/').to_owned(),
        );
        self
    }

    /// Reaches plain HTTP on loopback too, skipping the system's proxies,
    /// for a test's fake GitHub.
    pub fn for_loopback_fixtures(mut self) -> Self {
        self.loopback_fixtures = true;
        self
    }

    /// Runs `program` as `gh`.
    pub fn with_gh_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.gh_program = Some(program.into());
        self
    }

    /// Reads credentials from `variables` alone, rather than the Server's
    /// environment.
    pub fn with_environment<K: Into<String>, V: Into<String>>(
        mut self,
        variables: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        self.environment = ForgeEnvironment::Fixed(Arc::new(
            variables
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
        ));
        self
    }

    /// Looks for the session's own D-Bus in `directory` rather than the
    /// user's `/run/user/<uid>`.
    pub fn with_user_runtime_dir(mut self, directory: impl Into<PathBuf>) -> Self {
        self.user_runtime_dir = Some(directory.into());
        self
    }

    pub fn with_timings(mut self, timings: ForgeTimings) -> Self {
        self.timings = timings;
        self
    }
}

/// How many tokens' viewers are remembered.
const VIEWERS_KEPT: usize = 128;
/// How many pull requests' reads are kept.
const PULL_REQUESTS_KEPT: usize = 1024;
/// How many pull requests' checks are kept, each hundreds of names at most.
const CHECKS_KEPT: usize = 64;

/// A Server's Forges.
#[derive(Clone)]
pub struct Forge {
    inner: Arc<Inner>,
}

struct Inner {
    access: ForgeAccess,
    clock: ServerClock,
    settings: Box<dyn Fn() -> ForgeSettings + Send + Sync>,
    credentials: credentials::Credentials,
    client: OnceCell<reqwest::Client>,
    slots: Semaphore,
    limits: Arc<rate_limit::RateLimits>,
    etags: transport::Etags,
    batches: batch::Batcher,
    /// Whom each token speaks for, as `GET /user` last said: the last good
    /// answer standing in for as long as the host is rate limited or silent,
    /// so a good credential never reads as unauthenticated for want of
    /// quota, until the host answers or refuses it.
    viewers: ReadCache<TokenScope, Option<String>>,
    /// Short-lived, credential-scoped results selected in a composer.
    references: references::Cache,
    media: media::SignedUrls,
    /// How far each host's clock was last seen ahead of this Server's, in
    /// milliseconds, or behind it.
    ahead: std::sync::Mutex<BTreeMap<ForgeHost, i64>>,
    /// The pull requests read lately, by which each is.
    pull_requests: ReadCache<crate::protocol::PullRequestRef, PullRequestDetail>,
    /// The checks of those a person read by name lately.
    checks: ReadCache<crate::protocol::PullRequestRef, pr_watch::reads::PullRequestChecks>,
}

impl Forge {
    /// The Forges of a Server keeping its data in `data_dir`, reached as
    /// `access` says, reading time from `clock` and its Forge Settings from
    /// `settings` as each is needed.
    pub fn new(
        access: ForgeAccess,
        clock: ServerClock,
        data_dir: &Path,
        settings: impl Fn() -> ForgeSettings + Send + Sync + 'static,
    ) -> Self {
        let timings = access.timings.clone();
        let gh = Arc::new(gh::GhCli::new(gh::GhSettings {
            program: access
                .gh_program
                .clone()
                .unwrap_or_else(|| PathBuf::from("gh")),
            environment: access.environment.clone(),
            user_runtime_dir: access.user_runtime_dir.clone(),
            timeout: timings.gh_timeout,
            token_ttl: timings.gh_token_ttl,
            missing_ttl: timings.gh_missing_ttl,
            clock: clock.clone(),
        }));
        let credentials = credentials::Credentials {
            environment: access.environment.clone(),
            saved: Arc::new(tokens::SavedTokens::new(
                data_dir,
                timings.secret_store_timeout,
            )),
            gh,
            environment_tokens: credentials::tokens_of(&access.environment),
        };
        Self {
            inner: Arc::new(Inner {
                limits: rate_limit::RateLimits::new(
                    clock.clone(),
                    timings.pause_shortest,
                    timings.pause_longest,
                ),
                etags: transport::Etags::new(timings.etag_ttl),
                references: ReadCache::new(clock.clone(), 256, cache::ttl::LAST_GOOD),
                media: media::SignedUrls::new(timings.signed_url_ttl),
                access,
                clock: clock.clone(),
                settings: Box::new(settings),
                credentials,
                client: OnceCell::new(),
                slots: Semaphore::new(API_SLOTS),
                ahead: std::sync::Mutex::default(),
                batches: batch::Batcher::default(),
                // Whom a token spoke for stands however long its host is
                // paused or its quota kept back, until a read of it is
                // answered or refused outright.
                viewers: ReadCache::new(clock.clone(), VIEWERS_KEPT, Duration::MAX),
                pull_requests: ReadCache::new(
                    clock.clone(),
                    PULL_REQUESTS_KEPT,
                    cache::ttl::LAST_GOOD,
                ),
                checks: ReadCache::new(clock.clone(), CHECKS_KEPT, cache::ttl::LAST_GOOD),
            }),
        }
    }

    /// The one HTTP client every request is made with, built the first time
    /// one is: building it reads the system's proxy settings, which can take
    /// most of a second, so it is never built where no Forge is used. It
    /// speaks HTTPS alone but for a test's loopback fixtures, and follows no
    /// redirect by itself.
    pub(crate) async fn client(&self) -> Result<&reqwest::Client, ForgeError> {
        self.inner
            .client
            .get_or_try_init(|| self.client_with(|builder| builder))
            .await
    }

    /// Another such client, built as `building` has it besides.
    pub(crate) async fn client_with(
        &self,
        building: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder + Send + 'static,
    ) -> Result<reqwest::Client, ForgeError> {
        let loopback = self.inner.access.loopback_fixtures;
        tokio::task::spawn_blocking(move || {
            let builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .use_preconfigured_tls(crate::outbound_tls::platform_tls_config("GitHub"));
            let builder = if loopback {
                builder.no_proxy()
            } else {
                builder.https_only(true)
            };
            building(builder).build()
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| {
            ForgeError::new(
                ForgeErrorKind::UpstreamUnavailable,
                "no HTTP client could be built",
            )
        })
    }

    /// The Forge Settings as they stand now: each host's configuration, its
    /// enablement and SSH aliases among it.
    pub fn settings(&self) -> ForgeSettings {
        (self.inner.settings)()
    }

    /// The credential that speaks for the user on `host` now, or `pinned`
    /// where a multi-step operation holds one: what every request is made
    /// with.
    pub async fn credential(
        &self,
        host: &ForgeHost,
        pinned: Option<&ForgeCredential>,
    ) -> Result<ForgeCredential, ForgeError> {
        let settings = self.settings();
        self.inner
            .credentials
            .resolve(host, pinned, &settings)
            .await
    }

    /// Forgets what made `credential`, which its host refused: `gh`'s
    /// token, and whom it was thought to speak for.
    fn refused(&self, credential: &ForgeCredential) {
        self.inner.credentials.gh.forget(credential.host());
        self.inner.viewers.forget(credential.scope());
        self.inner.etags.forget_scope(credential.scope());
    }

    /// Until when `host` is paused for its rate limit for the credential
    /// that speaks for the user there now, where it is.
    pub async fn rate_limited_until(&self, host: &ForgeHost) -> Option<SessionTimestamp> {
        let credential = self.credential(host, None).await.ok()?;
        self.inner
            .limits
            .pauses
            .paused_until(ForgeKind::GitHub, credential.scope())
    }

    /// Whom `credential` speaks for, as `GET /user` says, remembered for a
    /// while, and the last good answer where the host is rate limited.
    async fn viewer(
        &self,
        credential: &ForgeCredential,
        priority: Priority,
    ) -> Result<Cached<Option<String>>, ForgeError> {
        let ttl = self.inner.access.timings.viewer_ttl;
        let forge = self.clone();
        let asked = credential.clone();
        self.inner
            .viewers
            .get(
                credential.scope().clone(),
                move |_| ttl,
                move || async move { forge.ask_viewer(&asked, priority).await },
            )
            .await
    }

    /// Whom `credential` speaks for, as `GET /user` says now.
    async fn ask_viewer(
        &self,
        credential: &ForgeCredential,
        priority: Priority,
    ) -> Result<Option<String>, ForgeError> {
        let answer = self
            .call(
                ApiRequest::get(credential.host().clone(), "/user")
                    .priority(priority)
                    .pinned(credential.clone()),
            )
            .await?;
        Ok(answer
            .json::<serde_json::Value>()?
            .get("login")
            .and_then(|login| login.as_str())
            .map(str::to_owned))
    }

    /// Every Forge Host this Server knows of: `github.com`; those its
    /// Settings name, or keep a token for; the one `GH_HOST` names; and,
    /// where `gh` is asked, those it is logged in to.
    async fn known_hosts(&self, ask_gh: bool) -> Vec<ForgeHost> {
        let settings = self.settings();
        let mut hosts = BTreeSet::from([ForgeHost::github()]);
        hosts.extend(
            settings
                .hosts
                .keys()
                .filter_map(|host| ForgeHost::parse(host)),
        );
        hosts.extend(self.inner.credentials.saved.hosts());
        hosts.extend(self.inner.credentials.gh_host());
        if ask_gh && let Ok(accounts) = self.inner.credentials.gh.accounts().await {
            hosts.extend(accounts.hosts.into_iter().map(|(host, _)| host));
        }
        // `github.com` first, the rest by name.
        let mut ordered = vec![ForgeHost::github()];
        ordered.extend(
            hosts
                .into_iter()
                .filter(|host| *host != ForgeHost::github()),
        );
        ordered
    }

    /// Whether Shaman finds `host` for itself, whatever Settings say: it is
    /// `github.com`, the host `GH_HOST` names, or one `gh` is signed in to.
    async fn discovered(&self, host: &ForgeHost) -> bool {
        *host == ForgeHost::github()
            || self.inner.credentials.gh_host().as_ref() == Some(host)
            || self
                .inner
                .credentials
                .gh
                .accounts()
                .await
                .is_ok_and(|accounts| accounts.hosts.iter().any(|(known, _)| known == host))
    }

    /// Every Forge Host this Server knows of and its Settings leave on.
    pub async fn enabled_hosts(&self) -> Vec<ForgeHost> {
        let hosts = self.known_hosts(true).await;
        let settings = self.settings();
        hosts
            .into_iter()
            .filter(|host| host_config(&settings, host).enabled)
            .collect()
    }

    /// Whether `host` is a Forge Host the Settings leave on, as far as is
    /// known of it without running `gh` or asking anything: what the Broker
    /// reads at every listing of its Tools (ADR-0112). One only `gh` knows is
    /// known once `gh` has been asked for its accounts.
    pub(crate) fn is_enabled_host(&self, host: &ForgeHost) -> bool {
        let settings = self.settings();
        host_config(&settings, host).enabled
            && (self.inner.credentials.recognised(host, &settings)
                || self.inner.credentials.gh.hosts_last_listed().contains(host))
    }

    /// Whether any Forge Host is on, as far as [`Self::is_enabled_host`]
    /// knows.
    pub(crate) fn any_host_enabled(&self) -> bool {
        let settings = self.settings();
        std::iter::once(ForgeHost::github())
            .chain(
                settings
                    .hosts
                    .keys()
                    .filter_map(|host| ForgeHost::parse(host)),
            )
            .chain(self.inner.credentials.saved.hosts())
            .chain(self.inner.credentials.gh_host())
            .chain(self.inner.credentials.gh.hosts_last_listed())
            .any(|host| host_config(&settings, &host).enabled)
    }

    /// Has `gh` asked for its accounts where `host` is known by nothing
    /// else, so that [`Self::is_enabled_host`] knows of it afterwards.
    pub(crate) async fn learn_of(&self, host: &ForgeHost) {
        if !self.inner.credentials.recognised(host, &self.settings()) {
            self.inner.credentials.gh_knows(host).await;
        }
    }

    /// How `host` stands, redacted, and the credential found for it, where
    /// one was, and why it cannot be used, where it cannot.
    async fn host_standing(
        &self,
        host: &ForgeHost,
        priority: Priority,
    ) -> (
        ForgeHostStatus,
        Option<ForgeCredential>,
        Option<ForgeErrorKind>,
    ) {
        let enabled = self
            .settings()
            .hosts
            .get(host.as_str())
            .is_none_or(|config| config.enabled);
        let mut status = ForgeHostStatus {
            kind: ForgeKind::GitHub,
            host: host.as_str().to_owned(),
            enabled,
            authenticated: false,
            viewer_login: None,
            rate_limited_until: None,
        };
        let credential = match self.credential(host, None).await {
            Ok(credential) => credential,
            Err(error) => return (status, None, Some(error.kind)),
        };
        status.rate_limited_until = self
            .inner
            .limits
            .pauses
            .paused_until(ForgeKind::GitHub, credential.scope());
        let problem = match self.viewer(&credential, priority).await {
            Ok(Cached::Fresh(login) | Cached::Revalidating(login)) => {
                status.authenticated = true;
                status.viewer_login = login;
                None
            }
            // The host is rate limited or silent, and took the credential
            // when last asked: it is still authenticated, and says why it
            // is not asked now.
            Ok(Cached::Stale { value, because }) => {
                status.authenticated = true;
                status.viewer_login = value;
                if let ForgeErrorKind::RateLimited { retry_at, .. } = because.kind {
                    status.rate_limited_until = retry_at.or(status.rate_limited_until);
                }
                Some(because.kind)
            }
            Err(error) => {
                if let ForgeErrorKind::RateLimited { retry_at, .. } = error.kind {
                    status.rate_limited_until = retry_at.or(status.rate_limited_until);
                }
                Some(error.kind)
            }
        };
        (status, Some(credential), problem)
    }

    /// How every Forge Host this Server knows of stands, redacted to what
    /// any reader may know — a Peer as much as its own Client: never where a
    /// credential came from, nor anything of it. A status sweep, so it
    /// spends none of the share of a quota kept for people.
    pub async fn status(&self) -> ForgeStatus {
        let hosts = self.known_hosts(true).await;
        let mut statuses = Vec::with_capacity(hosts.len());
        for host in hosts {
            statuses.push(self.host_standing(&host, Priority::Background).await.0);
        }
        ForgeStatus { hosts: statuses }
    }

    /// How every Forge Host stands, as this Server's own Client administers
    /// them, and how `gh` stands.
    pub async fn administration(&self) -> ForgeAdministration {
        let hosts = self.known_hosts(true).await;
        let mut diagnostics = Vec::with_capacity(hosts.len());
        for host in hosts {
            diagnostics.push(self.diagnostics(&host).await);
        }
        let standing = self.inner.credentials.gh.standing().await;
        ForgeAdministration {
            hosts: diagnostics,
            gh: GhDiagnostics {
                installed: standing.installed.unwrap_or(false),
                upgrade_suggested: standing.upgrade_suggested(),
                version: standing.version,
            },
        }
    }

    /// How `host` stands, as this Server's own Client administers it.
    pub async fn diagnostics(&self, host: &ForgeHost) -> ForgeHostDiagnostics {
        let settings = self.settings();
        let config = settings.hosts.get(host.as_str()).cloned();
        let (status, credential, problem) = self.host_standing(host, Priority::Interactive).await;
        let saved_token = self
            .inner
            .credentials
            .saved
            .record(host)
            .map(|record| ForgeSavedToken {
                hint: record.hint,
                storage_tier: record.tier.into(),
                login: record.login,
            });
        let discovered = self.discovered(host).await;
        ForgeHostDiagnostics {
            status,
            configured: config.is_some(),
            discovered,
            config: config.unwrap_or_default(),
            environment_variable: credential
                .as_ref()
                .and_then(ForgeCredential::environment_variable)
                .map(str::to_owned),
            auth_source: credential.map(|credential| credential.source()),
            saved_token,
            problem,
        }
    }

    /// Whom `token` speaks for on `host`, as the host says live: what a
    /// token is checked by before it is saved.
    pub async fn check_token(
        &self,
        host: &ForgeHost,
        token: Zeroizing<String>,
    ) -> Result<String, ForgeError> {
        let credential = ForgeCredential::new(
            host.clone(),
            Secret::new(token),
            crate::protocol::ForgeAuthSource::Settings,
        );
        match self.ask_viewer(&credential, Priority::Interactive).await? {
            Some(login) => Ok(login),
            None => Err(ForgeError::new(
                ForgeErrorKind::Unauthenticated,
                format!("{host} did not say whom the token speaks for"),
            )),
        }
    }

    /// Checks `token` against `host`, and saves it for the host once the
    /// host takes it: never one it refuses.
    pub async fn save_token(
        &self,
        host: &ForgeHost,
        token: Zeroizing<String>,
    ) -> Result<ForgeHostDiagnostics, ForgeError> {
        // Held as it is checked and as it is saved, so it is known for what it
        // is in all that is said of either.
        let held = Secret::new(token.clone());
        let login = self.check_token(host, token).await?;
        self.inner
            .credentials
            .saved
            .save(host, held, Some(login))
            .await
            .map_err(|error| {
                ForgeError::new(
                    ForgeErrorKind::UpstreamUnavailable,
                    format!("the token could not be saved: {error:#}"),
                )
            })?;
        Ok(self.diagnostics(host).await)
    }

    /// Forgets the token saved for `host`.
    pub async fn remove_token(&self, host: &ForgeHost) -> Result<(), ForgeError> {
        self.inner
            .credentials
            .saved
            .remove(host)
            .await
            .map_err(|error| {
                ForgeError::new(
                    ForgeErrorKind::UpstreamUnavailable,
                    format!("the token could not be forgotten: {error:#}"),
                )
            })
    }

    /// Forgets everything remembered of `host`'s credentials — what `gh`
    /// said, whom each token speaks for — and reads how it stands afresh.
    pub async fn recheck(&self, host: &ForgeHost) -> ForgeHostDiagnostics {
        self.inner.credentials.gh.forget_all();
        // Every viewer is read afresh, the last good still standing in for
        // one the host does not answer.
        self.inner.viewers.invalidate_all();
        self.known_hosts(true).await;
        self.diagnostics(host).await
    }
}

impl fmt::Debug for Forge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Forge").finish_non_exhaustive()
    }
}

/// The configuration `settings` give `host`, its default where they give
/// none.
pub fn host_config(settings: &ForgeSettings, host: &ForgeHost) -> ForgeHostConfig {
    settings
        .hosts
        .get(host.as_str())
        .cloned()
        .unwrap_or_default()
}
