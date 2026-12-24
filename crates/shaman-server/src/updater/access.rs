//! Where a build's updates come from, if anywhere, and how often it looks: the compile-time official-release gate,
//! the test override sealed out of release builds, and the timings a Server checks by (ADR-0099).

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[cfg(shaman_updater_test_override)]
use serde::Deserialize;
use shaman_release_manifest::{EMBEDDED_PUBLIC_KEYS, REPOSITORY, TrustedKey, Version};

use crate::protocol::update::{InstallKind, UpdateEligibility};

#[cfg(all(shaman_release_build, feature = "updater-test-override"))]
compile_error!(
    "a build stamped SHAMAN_RELEASE_TRACK must not compile in the updater's test override; build the dry run \
     without SHAMAN_RELEASE_TRACK or without --features updater-test-override"
);

/// The Release Track a build was stamped with at compile time: CI's release builds alone are.
pub(crate) const RELEASE_TRACK: Option<&str> = option_env!("SHAMAN_RELEASE_TRACK");

/// The Apple Developer ID Team a macOS release build verifies an update was signed by (ADR-0098); unset, the check
/// is skipped.
pub(crate) const APPLE_TEAM_ID: Option<&str> = option_env!("SHAMAN_APPLE_TEAM_ID");

/// The target this build is for, which names the archive of a release it installs.
pub const TARGET_TRIPLE: &str = env!("SHAMAN_TARGET_TRIPLE");

/// The environment variable naming the JSON file of the updater's test override, read only by a build that compiles
/// the override in.
#[cfg(shaman_updater_test_override)]
pub const TEST_CONFIG_VARIABLE: &str = "SHAMAN_TEST_UPDATE_CONFIG";

/// Where official releases are published: `HEAD <base>/releases/latest`, and `<base>/releases/download/<tag>/`.
const RELEASES_BASE: &str = "https://github.com";

/// The version of this build, as its manifest names it.
pub fn this_version() -> Version {
    env!("CARGO_PKG_VERSION")
        .parse()
        .expect("the package version is a stable version")
}

/// How often a Server looks for a newer release, and how long the updater waits on what it does.
#[derive(Clone, Copy, Debug)]
pub struct UpdaterTimings {
    /// How long after its start a Server first checks.
    pub initial_check: Duration,
    /// How long after a check a Server checks again.
    pub poll_interval: Duration,
    /// How often to reconsider an automatic download deferred for low data.
    pub network_recheck: Duration,
    /// How often to check for a restriction during a background transfer.
    pub download_network_recheck: Duration,
    /// How long after the first of a run of failed checks the next is tried, doubling for each further one up to
    /// `backoff_max`.
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    /// How often, at most, a download's progress is told to Clients, besides at each further twentieth of it.
    pub progress_interval: Duration,
    /// How long an apply is waited on to stop the Server before it is held to have failed.
    pub apply_watchdog: Duration,
    /// How long a request for a release's documents may take.
    pub request_timeout: Duration,
    /// How long a download may go without a byte arriving before it is given up.
    pub download_idle_timeout: Duration,
    /// How long an apply waits for the Server it replaces to stop and let the Channel go.
    pub stop_timeout: Duration,
    /// How long an apply waits for the new Server to be ready before it rolls the update back.
    pub health_timeout: Duration,
    /// How long a Server an apply launches waits on the election the apply still holds while it starts.
    pub election_handoff: Duration,
    /// How long an apply gives the desktop app to close of itself once the update is committed.
    pub desktop_exit_wait: Duration,
    /// How long an apply gives the desktop app to close once asked.
    pub desktop_close_wait: Duration,
    /// How long asking the macOS desktop app to quit, as its user would, may take to answer.
    pub desktop_quit_script_timeout: Duration,
}

impl Default for UpdaterTimings {
    fn default() -> Self {
        Self {
            initial_check: Duration::from_secs(30),
            poll_interval: Duration::from_secs(6 * 60 * 60),
            network_recheck: Duration::from_secs(60),
            download_network_recheck: Duration::from_secs(3),
            backoff_initial: Duration::from_secs(15 * 60),
            backoff_max: Duration::from_secs(4 * 60 * 60),
            progress_interval: Duration::from_millis(250),
            apply_watchdog: Duration::from_secs(10),
            request_timeout: Duration::from_secs(60),
            download_idle_timeout: Duration::from_secs(60),
            stop_timeout: Duration::from_secs(30),
            health_timeout: Duration::from_secs(60),
            election_handoff: Duration::from_secs(60),
            desktop_exit_wait: crate::protocol::update::DESKTOP_EXIT_WAIT,
            desktop_close_wait: crate::protocol::update::DESKTOP_CLOSE_WAIT,
            desktop_quit_script_timeout: crate::protocol::update::DESKTOP_QUIT_SCRIPT_TIMEOUT,
        }
    }
}

impl UpdaterTimings {
    /// How long to wait before the next check after `failures` failed in a row: none failed, the poll interval;
    /// otherwise the initial backoff doubled for each further one, at most the cap.
    pub fn after_failures(&self, failures: u32) -> Duration {
        if failures == 0 {
            return self.poll_interval;
        }
        let doubled = self
            .backoff_initial
            .saturating_mul(2u32.saturating_pow(failures.saturating_sub(1).min(16)));
        doubled.min(self.backoff_max).min(self.poll_interval)
    }
}

/// Where releases are published and the keys their manifests are trusted by.
#[derive(Clone, Debug)]
pub struct ReleaseSource {
    /// The base under which `releases/latest` and `releases/download/<tag>/<file>` are asked for, with no trailing
    /// `/`: `https://github.com/jake-tucker/shaman` for official releases.
    pub(crate) base_url: String,
    pub(crate) trusted_keys: Arc<[TrustedKey]>,
}

impl ReleaseSource {
    /// Official releases, trusted by the keys compiled in.
    pub fn official() -> Self {
        Self {
            base_url: format!("{RELEASES_BASE}/{REPOSITORY}"),
            trusted_keys: EMBEDDED_PUBLIC_KEYS.into(),
        }
    }

    /// Releases served at `base_url`, trusted by `trusted_keys`: a test's, or a dry run's.
    pub fn served_at(base_url: impl Into<String>, trusted_keys: Vec<TrustedKey>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            trusted_keys: trusted_keys.into(),
        }
    }

    /// Whether releases are served over plain HTTP on this machine, as only a test's or a dry run's are; anything
    /// else is reached over HTTPS alone.
    pub(crate) fn on_loopback(&self) -> bool {
        let Ok(url) = reqwest::Url::parse(&self.base_url) else {
            return false;
        };
        if url.scheme() != "http" {
            return false;
        }
        // The host as the URL reads it, an IPv6 address in its brackets.
        let Some(host) = url.host_str() else {
            return false;
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    }

    pub(crate) fn latest_url(&self) -> String {
        format!("{}/releases/latest", self.base_url)
    }

    pub(crate) fn download_url(&self, tag: &str, filename: &str) -> String {
        format!("{}/releases/download/{tag}/{filename}", self.base_url)
    }
}

/// What is installed, and where, as an update would replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallTarget {
    pub kind: InstallKind,
    /// The binary, or the app bundle or directory, an update replaces.
    pub path: PathBuf,
    pub eligibility: UpdateEligibility,
}

/// Where the updater learns what is installed.
#[derive(Clone, Debug)]
pub enum InstallSource {
    /// This executable, as it is classified where it runs.
    ThisExecutable,
    /// An install a test poses.
    Posed(InstallTarget),
}

/// How the unpacked payload of an update is held to being the release's own before it is called ready.
#[derive(Clone, Debug)]
pub struct PayloadChecks {
    /// The code-signing requirements a payload is held to on macOS; `None` skips the check, as a build with no
    /// Team ID compiled in does.
    pub code_signature: Option<CodeRequirements>,
    pub smoke: SmokeCheck,
}

/// The code-signing requirements, in Apple's requirement language, the unpacked bare `shaman`, desktop app and the
/// `shaman` nested in it are each held to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeRequirements {
    pub bare: String,
    pub desktop: String,
    pub nested: String,
}

impl CodeRequirements {
    /// What a release's binaries are signed with: Apple's Developer ID anchor, the release's Team, and the
    /// identifier each is signed under (ADR-0050, ADR-0083).
    pub fn developer_id(team: &str) -> Self {
        let signed = |identifier: &str| {
            format!(
                "identifier \"{identifier}\" and anchor apple generic \
                 and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
                 and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
                 and certificate leaf[subject.OU] = \"{team}\""
            )
        };
        Self {
            bare: signed("ai.shaman.cli"),
            desktop: signed("ai.shaman.desktop"),
            nested: signed("ai.shaman.cli"),
        }
    }
}

/// How the unpacked `shaman` is run before an update is called ready.
#[derive(Clone, Debug)]
pub enum SmokeCheck {
    /// `shaman --version` must exit cleanly naming the release's version.
    RunVersion,
    /// What a test poses the check to answer.
    Posed(Result<(), String>),
}

/// What resolves once the apply helper exits.
pub type HelperExit = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// What a test stands in for spawning the apply helper with: called with the helper's executable and its handoff,
/// answering what resolves once the helper it stands in for exits.
pub type LaunchHelper =
    dyn Fn(&std::path::Path, &std::path::Path) -> std::io::Result<HelperExit> + Send + Sync;

/// How the Server starts the apply helper where its Client does not: as a detached process of this executable, or
/// as a test records it.
#[derive(Clone)]
pub enum ApplyLauncher {
    Detached,
    /// Called with the helper's executable and the handoff it reads, in place of spawning it.
    Posed(Arc<LaunchHelper>),
}

impl std::fmt::Debug for ApplyLauncher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Detached => f.write_str("Detached"),
            Self::Posed(_) => f.write_str("Posed"),
        }
    }
}

/// Everything the updater is given: where releases come from, if anywhere, what this build is and where it is
/// installed, how its payload is checked, and its timings. A Server is handed it in its `ServerTimings`.
#[derive(Clone, Debug)]
pub struct UpdaterAccess {
    /// Where releases come from; `None` for a build that follows no Release Track, which asks nothing of the
    /// network.
    pub(crate) source: Option<ReleaseSource>,
    /// Whether a Server on a Channel other than the release one follows the source too, as only a test does.
    pub(crate) any_channel: bool,
    pub(crate) running_version: Version,
    pub(crate) install: InstallSource,
    pub(crate) checks: PayloadChecks,
    pub(crate) target_triple: String,
    pub(crate) launcher: ApplyLauncher,
    /// A test's changing data preference, independent of the host network.
    network_restricted: Option<Arc<AtomicBool>>,
    pub timings: UpdaterTimings,
}

impl Default for UpdaterAccess {
    fn default() -> Self {
        Self::for_this_build()
    }
}

impl UpdaterAccess {
    /// What this build follows: official releases where it was stamped with the stable Release Track, the test
    /// override's where it compiles one in and the environment names one, and nothing otherwise.
    pub fn for_this_build() -> Self {
        #[cfg(shaman_updater_test_override)]
        if let Some(path) = std::env::var_os(TEST_CONFIG_VARIABLE) {
            match TestOverride::read(std::path::Path::new(&path)) {
                Ok(overridden) => return overridden.access(),
                Err(error) => tracing::warn!(
                    "the updater's test override at {} is ignored: {error}",
                    std::path::Path::new(&path).display()
                ),
            }
        }
        Self::of_this_executable(
            (RELEASE_TRACK == Some("stable")).then(ReleaseSource::official),
            this_version(),
            UpdaterTimings::default(),
        )
    }

    /// This executable following `source`, if anything, as the version `running_version`, under `timings`: its own
    /// install, checked as this build checks a payload.
    fn of_this_executable(
        source: Option<ReleaseSource>,
        running_version: Version,
        timings: UpdaterTimings,
    ) -> Self {
        Self {
            source,
            any_channel: false,
            running_version,
            install: InstallSource::ThisExecutable,
            checks: PayloadChecks {
                code_signature: APPLE_TEAM_ID.map(CodeRequirements::developer_id),
                smoke: SmokeCheck::RunVersion,
            },
            target_triple: TARGET_TRIPLE.to_owned(),
            launcher: ApplyLauncher::Detached,
            network_restricted: None,
            timings,
        }
    }

    /// Follows nothing: a build that is not an official release.
    pub fn dev_build() -> Self {
        Self {
            source: None,
            ..Self::for_this_build()
        }
    }

    /// Follows the releases `source` serves on any Channel, as a test's Server does.
    pub fn following(source: ReleaseSource) -> Self {
        Self {
            source: Some(source),
            any_channel: true,
            ..Self::for_this_build()
        }
    }

    pub fn with_running_version(mut self, version: Version) -> Self {
        self.running_version = version;
        self
    }

    pub fn with_install(mut self, install: InstallTarget) -> Self {
        self.install = InstallSource::Posed(install);
        self
    }

    pub fn with_checks(mut self, checks: PayloadChecks) -> Self {
        self.checks = checks;
        self
    }

    pub fn with_target_triple(mut self, triple: impl Into<String>) -> Self {
        self.target_triple = triple.into();
        self
    }

    pub fn with_launcher(mut self, launcher: ApplyLauncher) -> Self {
        self.launcher = launcher;
        self
    }

    /// Pose the system's low data preference, including for a loopback release server.
    pub fn with_network_restricted(mut self, restricted: Arc<AtomicBool>) -> Self {
        self.network_restricted = Some(restricted);
        self
    }

    pub(crate) async fn network_restricted(&self) -> bool {
        if let Some(restricted) = &self.network_restricted {
            return restricted.load(Ordering::Relaxed);
        }
        // Local dry runs and test releases use no internet data.
        if self.source.as_ref().is_none_or(ReleaseSource::on_loopback) {
            return false;
        }
        super::network::restricted().await
    }

    pub fn with_timings(mut self, timings: UpdaterTimings) -> Self {
        self.timings = timings;
        self
    }

    /// The releases a Server on `channel` follows, if any: none for a build that follows none, and none on any
    /// Channel but the release one unless this was made to follow its source on any.
    pub(crate) fn source_for(&self, release_channel: bool) -> Option<&ReleaseSource> {
        self.source
            .as_ref()
            .filter(|_| release_channel || self.any_channel)
    }

    /// The configured release source regardless of channel (used when a dev or
    /// non-release channel explicitly opts in via `--install-release`).
    pub(crate) fn configured_source(&self) -> Option<&ReleaseSource> {
        self.source.as_ref()
    }

    pub fn running_version(&self) -> Version {
        self.running_version
    }
}

/// The test override, as `SHAMAN_TEST_UPDATE_CONFIG` names it: where releases are served and the keys they are
/// trusted by, timings at a test's scale, and the version each binary a test runs reports, by its build identity.
/// `docs/release-signing.md` documents its shape for the dry run of a release.
#[cfg(shaman_updater_test_override)]
#[derive(Debug, Deserialize)]
struct TestOverride {
    base_url: String,
    /// The public keys releases are trusted by, as hex; omitted, the keys this build embeds, so a dry run verifies a
    /// release as an installed build would.
    #[serde(default)]
    trusted_keys_hex: Option<Vec<String>>,
    #[serde(default)]
    allow_non_release_channel: bool,
    #[serde(default)]
    timings_ms: TestTimings,
    default_version: Option<Version>,
    #[serde(default)]
    binaries: std::collections::HashMap<String, TestBinary>,
    /// The faults an apply helper meets on its disk (`apply::disk::faults::FaultyFs::named`).
    #[serde(default)]
    apply_faults: Vec<String>,
}

#[cfg(shaman_updater_test_override)]
#[derive(Debug, Default, Deserialize)]
struct TestTimings {
    initial_check: Option<u64>,
    poll: Option<u64>,
    backoff_base: Option<u64>,
    health_timeout: Option<u64>,
    stop_timeout: Option<u64>,
    election_handoff: Option<u64>,
    desktop_exit_wait: Option<u64>,
    desktop_close_wait: Option<u64>,
    desktop_quit_script_timeout: Option<u64>,
}

#[cfg(shaman_updater_test_override)]
#[derive(Debug, Deserialize)]
struct TestBinary {
    version: Version,
    #[serde(default)]
    role: TestRole,
    #[serde(default)]
    fault_mode: FaultMode,
}

/// What a binary a test patches apart runs as.
#[cfg(shaman_updater_test_override)]
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TestRole {
    /// Shaman itself.
    #[default]
    Shaman,
    /// A stand-in for the desktop app, which an apply closes and opens again (`updater::standin`).
    StandinDesktop,
}

/// How a binary a test patches apart fails, to show an apply recovers.
#[cfg(shaman_updater_test_override)]
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FaultMode {
    #[default]
    Healthy,
    /// As a Server, migrates the Session database past any schema an older build reads, then crashes before it is
    /// ready, leaving the migration in the WAL.
    MigrateThenCrash,
    /// As a Server, never becomes ready.
    HangBeforeHealth,
    /// Fails `shaman --version`, so the update's smoke check refuses it.
    FailSmokeCheck,
    /// As the stand-in desktop app, refuses every request to close.
    RefuseClose,
}

/// The faults the test override has an apply helper meet on its disk, where it is in force.
#[cfg(shaman_updater_test_override)]
pub(crate) fn test_apply_faults() -> Vec<String> {
    std::env::var_os(TEST_CONFIG_VARIABLE)
        .and_then(|path| TestOverride::read(std::path::Path::new(&path)).ok())
        .map(|overridden| overridden.apply_faults)
        .unwrap_or_default()
}

/// What the test override says of this binary, where the override is in force and names it: its role and how it
/// fails.
#[cfg(shaman_updater_test_override)]
pub fn this_test_binary() -> Option<(TestRole, FaultMode)> {
    let path = std::env::var_os(TEST_CONFIG_VARIABLE)?;
    let overridden = TestOverride::read(std::path::Path::new(&path)).ok()?;
    let binary = overridden.this_binary()?;
    Some((binary.role, binary.fault_mode))
}

#[cfg(shaman_updater_test_override)]
impl TestOverride {
    fn read(path: &std::path::Path) -> anyhow::Result<Self> {
        let text = std::fs::read(path)?;
        Ok(serde_json::from_slice(&text)?)
    }

    /// What the override says of this binary, named by its build identity whole or by its marker's hex alone.
    fn this_binary(&self) -> Option<&TestBinary> {
        let identity = crate::build_identity::for_current_executable().ok()?;
        let hex = identity
            .strip_prefix("shaman-build-v1:")
            .unwrap_or(&identity);
        self.binaries
            .get(&identity)
            .or_else(|| self.binaries.get(hex))
    }

    fn access(self) -> UpdaterAccess {
        let keys = match &self.trusted_keys_hex {
            Some(given) => given
                .iter()
                .filter_map(|hex| {
                    let key = TrustedKey::parse_public_key_hex(hex);
                    if key.is_none() {
                        tracing::warn!(
                            "the updater's test override names a key that is not one: {hex}"
                        );
                    }
                    key
                })
                .collect(),
            None => EMBEDDED_PUBLIC_KEYS.to_vec(),
        };
        let mut timings = UpdaterTimings::default();
        let millis = Duration::from_millis;
        if let Some(initial) = self.timings_ms.initial_check {
            timings.initial_check = millis(initial);
        }
        if let Some(poll) = self.timings_ms.poll {
            timings.poll_interval = millis(poll);
        }
        if let Some(base) = self.timings_ms.backoff_base {
            timings.backoff_initial = millis(base);
            timings.backoff_max = millis(base.saturating_mul(16));
        }
        let set = |timing: &mut Duration, value: Option<u64>| {
            if let Some(value) = value {
                *timing = millis(value);
            }
        };
        let given = &self.timings_ms;
        set(&mut timings.health_timeout, given.health_timeout);
        set(&mut timings.stop_timeout, given.stop_timeout);
        set(&mut timings.election_handoff, given.election_handoff);
        set(&mut timings.desktop_exit_wait, given.desktop_exit_wait);
        set(&mut timings.desktop_close_wait, given.desktop_close_wait);
        set(
            &mut timings.desktop_quit_script_timeout,
            given.desktop_quit_script_timeout,
        );
        let running_version = self
            .this_binary()
            .map(|binary| binary.version)
            .or(self.default_version)
            .unwrap_or_else(this_version);
        UpdaterAccess {
            any_channel: self.allow_non_release_channel,
            ..UpdaterAccess::of_this_executable(
                Some(ReleaseSource::served_at(self.base_url, keys)),
                running_version,
                timings,
            )
        }
    }
}

/// The version this binary reports as its own: its package's, or under the test override the one the override gives
/// it, so binaries a test patches apart report the versions it means them to.
pub fn reported_version() -> String {
    #[cfg(shaman_updater_test_override)]
    if std::env::var_os(TEST_CONFIG_VARIABLE).is_some() {
        return UpdaterAccess::for_this_build().running_version.to_string();
    }
    this_version().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_its_start_to_its_cap_and_rests_at_the_poll_interval() {
        let timings = UpdaterTimings::default();
        let minutes = |m: u64| Duration::from_secs(m * 60);
        assert_eq!(timings.after_failures(0), minutes(6 * 60));
        assert_eq!(timings.after_failures(1), minutes(15));
        assert_eq!(timings.after_failures(2), minutes(30));
        assert_eq!(timings.after_failures(3), minutes(60));
        assert_eq!(timings.after_failures(4), minutes(120));
        assert_eq!(timings.after_failures(5), minutes(240));
        assert_eq!(timings.after_failures(6), minutes(240));
        assert_eq!(timings.after_failures(60), minutes(240));
    }

    #[test]
    fn only_releases_served_on_this_machine_are_reached_over_plain_http() {
        let at = |base: &str| ReleaseSource::served_at(base, Vec::new()).on_loopback();
        assert!(at("http://127.0.0.1:4000"));
        assert!(at("http://localhost:4000/"));
        assert!(at("http://[::1]:4000"));
        assert!(!at("http://example.com"));
        assert!(!at("http://10.0.0.1:4000"));
        assert!(!at("https://127.0.0.1:4000"));
        assert!(
            !at("http://localhost:80@example.com"),
            "a user name is no host"
        );
        assert!(!at("http://127.0.0.1@example.com/"));
        assert!(!at("http://localhost.example.com"));
        assert!(at("http://127.0.0.2:4000"));
        assert!(!ReleaseSource::official().on_loopback());
    }

    #[test]
    fn official_releases_are_github_releases_of_the_repository() {
        let official = ReleaseSource::official();
        assert_eq!(
            official.latest_url(),
            "https://github.com/jake-tucker/shaman/releases/latest"
        );
        assert_eq!(
            official.download_url("v0.5.3", "manifest.json"),
            "https://github.com/jake-tucker/shaman/releases/download/v0.5.3/manifest.json"
        );
    }

    #[test]
    fn a_build_not_stamped_for_release_follows_nothing() {
        // Tests are never built with SHAMAN_RELEASE_TRACK, so this build is a development one, and no test sets the
        // override's variable for the whole process.
        assert_eq!(RELEASE_TRACK, None);
        let access = UpdaterAccess::dev_build();
        assert!(access.source_for(true).is_none());
        assert!(access.source_for(false).is_none());
    }

    #[test]
    fn a_followed_source_is_followed_on_any_channel_only_where_asked() {
        let mut access =
            UpdaterAccess::following(ReleaseSource::served_at("http://127.0.0.1:1", Vec::new()));
        assert!(access.source_for(false).is_some());
        access.any_channel = false;
        assert!(access.source_for(false).is_none());
        assert!(access.source_for(true).is_some());
    }

    #[test]
    fn the_release_requirement_names_the_team_and_each_identifier() {
        let requirements = CodeRequirements::developer_id("ABCDE12345");
        assert!(requirements.bare.contains("identifier \"ai.shaman.cli\""));
        assert!(
            requirements
                .desktop
                .contains("identifier \"ai.shaman.desktop\"")
        );
        assert!(requirements.nested.contains("identifier \"ai.shaman.cli\""));
        assert!(
            requirements
                .bare
                .contains("certificate leaf[subject.OU] = \"ABCDE12345\"")
        );
        assert!(requirements.bare.contains("anchor apple generic"));
    }

    #[cfg(shaman_updater_test_override)]
    #[test]
    fn the_test_override_reads_its_documented_shape() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let key = "11".repeat(32);
        std::fs::write(
            file.path(),
            format!(
                r#"{{
                    "base_url": "http://127.0.0.1:4000/",
                    "trusted_keys_hex": ["{key}"],
                    "allow_non_release_channel": true,
                    "timings_ms": {{ "initial_check": 10, "poll": 200, "backoff_base": 20, "health_timeout": 3000, "desktop_exit_wait": 500 }},
                    "default_version": "0.1.0",
                    "binaries": {{ "00": {{ "version": "0.2.0", "role": "shaman", "fault_mode": "healthy" }} }}
                }}"#
            ),
        )
        .unwrap();
        let access = TestOverride::read(file.path()).unwrap().access();
        let source = access.source_for(false).expect("follows on any channel");
        assert_eq!(source.base_url, "http://127.0.0.1:4000");
        assert_eq!(source.trusted_keys.len(), 1);
        assert_eq!(access.running_version, Version::new(0, 1, 0));
        assert_eq!(access.timings.initial_check, Duration::from_millis(10));
        assert_eq!(access.timings.poll_interval, Duration::from_millis(200));
        assert_eq!(access.timings.backoff_initial, Duration::from_millis(20));
    }

    #[cfg(shaman_updater_test_override)]
    #[test]
    fn a_dry_run_naming_no_keys_trusts_the_keys_this_build_embeds() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), r#"{ "base_url": "http://127.0.0.1:4000" }"#).unwrap();
        let access = TestOverride::read(file.path()).unwrap().access();
        let source = access.source_for(true).expect("follows the release served");
        assert_eq!(&*source.trusted_keys, EMBEDDED_PUBLIC_KEYS);
        assert!(
            access.source_for(false).is_none(),
            "on the release channel alone"
        );
        assert_eq!(access.running_version, this_version());
    }

    /// The configuration `docs/release-signing.md` gives the live dry run, read as the client reads it.
    #[cfg(shaman_updater_test_override)]
    #[test]
    fn the_dry_run_documented_is_read_as_the_runbook_says() {
        let runbook = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/release-signing.md"),
        )
        .unwrap();
        let dry_run = &runbook[runbook
            .find("### The live dry run")
            .expect("the runbook documents the dry run")..];
        let json = dry_run
            .split("```json")
            .nth(1)
            .and_then(|block| block.split("```").next())
            .expect("the dry run's configuration");
        let config: serde_json::Value = serde_json::from_str(json).unwrap();
        assert!(
            config.get("trusted_keys_hex").is_none(),
            "the dry run trusts the keys the build embeds"
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), json).unwrap();
        let overridden = TestOverride::read(file.path()).unwrap();
        assert_eq!(
            overridden.binaries["<build identity>"].version,
            Version::new(0, 0, 1)
        );
        let access = overridden.access();
        let source = access
            .source_for(false)
            .expect("followed on the dry run's own channel");
        assert_eq!(&*source.trusted_keys, EMBEDDED_PUBLIC_KEYS);
        assert!(source.on_loopback());
        for route in [
            "HEAD <base>/releases/latest",
            "GET <base>/releases/download/vX.Y.Z/<file>",
            "__build-identity",
        ] {
            assert!(dry_run.contains(route), "the dry run names {route}");
        }
    }
}
