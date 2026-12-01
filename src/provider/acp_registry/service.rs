//! [`AcpInstalls`]: browsing the ACP Registry, and installing, updating and forgetting the
//! Providers installed from it, which it offers the [`ProviderRegistry`] as it does.

use std::{
    collections::HashSet,
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::Url;
use tokio::sync::watch;

use crate::{
    protocol::{
        AcpChannel, ProviderId, ProviderSource, RegistryCatalog, RegistryCatalogEntry,
        RegistryInstall, RegistryInstallRequest,
    },
    provider::ProviderRegistry,
};

use super::{
    Entry, Platform, RegistryUnreachable,
    fetch::{Fetched, RegistryFetcher},
    http::RegistryHttp,
    installs::{
        INSTALLS_DIRECTORY, InstallRecord, Installs, provider_directory, safe_version,
        version_directory,
    },
    manifest::sanitized_env,
    unpack::{self, UnpackFailure, command_key, relative_command},
};

/// How long downloading one archive may take.
pub(crate) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// The most one archive may be: far past any the Registry publishes, but short of filling a
/// disk.
pub(crate) const MOST_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// What each staging directory's name begins with, beside the versions it is unpacked
/// beside, so one an interrupted install left is known for what it is.
const STAGING_PREFIX: &str = ".staging-";

/// Whether a toolchain, `npx` or `uvx`, is there to launch a package through.
pub type ToolchainLookup = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Why an install, update or uninstall from the ACP Registry was refused. What each says is
/// one sentence the user reads, naming no value a manifest's `env` holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallRefusal {
    /// Another install, update or uninstall of the same Provider is under way.
    Busy { provider: ProviderId },
    /// The Registry offers no Provider by this ID, or none Shaman installs: a Native
    /// Provider's counterpart, or a compatibility alias.
    NotOffered { provider: ProviderId },
    /// The Provider is already installed, and is updated rather than installed again.
    AlreadyInstalled { provider: ProviderId },
    /// The Provider is not installed from the Registry.
    NotInstalled { provider: ProviderId },
    /// The channel asked for is not one the Provider may be installed through here.
    ChannelUnavailable {
        channel: AcpChannel,
        available: Vec<AcpChannel>,
    },
    /// The channel the user chose is one the Registry's newer version no longer offers.
    StickyChannelDropped {
        channel: AcpChannel,
        available: Vec<AcpChannel>,
    },
    /// No channel the Provider offers runs on this machine.
    PlatformUnsupported { provider: ProviderId },
    /// The toolchain the channel launches through is not installed.
    ToolchainMissing { channel: AcpChannel, fix: String },
    /// The Registry could not be read, and nothing read of it before is kept.
    Registry(RegistryUnreachable),
    /// The Registry names a download Shaman refuses to fetch: not over HTTPS.
    InsecureDownload { url: String },
    /// The download failed.
    Download { detail: String },
    /// The download does not match the digest the Registry published for it.
    ChecksumMismatch,
    /// What was downloaded could not be unpacked safely.
    Unpack(UnpackFailure),
    /// The version to install is the one a retired runtime still runs from.
    VersionInUse { version: String },
    /// The Registry names a version no directory may be named after.
    MalformedVersion { version: String },
    /// Shaman's own files could not be written.
    Storage { detail: String },
}

fn channels(available: &[AcpChannel]) -> String {
    if available.is_empty() {
        return "none here".to_owned();
    }
    available
        .iter()
        .map(|channel| channel.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

impl std::fmt::Display for InstallRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { provider } => write!(
                formatter,
                "{provider} is already being installed, updated or uninstalled; try again once \
                 that has finished"
            ),
            Self::NotOffered { provider } => {
                write!(
                    formatter,
                    "the ACP registry offers no {provider} to install"
                )
            }
            Self::AlreadyInstalled { provider } => {
                write!(
                    formatter,
                    "{provider} is already installed; update it instead"
                )
            }
            Self::NotInstalled { provider } => {
                write!(
                    formatter,
                    "{provider} is not installed from the ACP registry"
                )
            }
            Self::ChannelUnavailable { channel, available } => write!(
                formatter,
                "it cannot be installed through {channel} on this machine; available channels: {}",
                channels(available)
            ),
            Self::StickyChannelDropped { channel, available } => write!(
                formatter,
                "its newer version is no longer offered through {channel}, the channel it was \
                 installed through; choose one of the available channels to update: {}",
                channels(available)
            ),
            Self::PlatformUnsupported { provider } => write!(
                formatter,
                "the ACP registry offers no build of {provider} for this machine"
            ),
            Self::ToolchainMissing { fix, .. } => formatter.write_str(fix),
            Self::Registry(unreachable) => unreachable.fmt(formatter),
            Self::InsecureDownload { url } => write!(
                formatter,
                "the ACP registry names a download that is not over HTTPS, which Shaman \
                 refuses: {url}"
            ),
            Self::Download { detail } => write!(formatter, "the download failed: {detail}"),
            Self::ChecksumMismatch => formatter.write_str(
                "the download does not match the checksum the ACP registry published for it, \
                 so nothing was installed",
            ),
            Self::Unpack(failure) => failure.fmt(formatter),
            Self::VersionInUse { version } => write!(
                formatter,
                "version {version} is still running in a session; try again once it is idle"
            ),
            Self::MalformedVersion { version } => write!(
                formatter,
                "the ACP registry names a version Shaman cannot install: {version}"
            ),
            Self::Storage { detail } => {
                write!(formatter, "Shaman could not write its own files: {detail}")
            }
        }
    }
}

fn storage(error: impl std::fmt::Display) -> InstallRefusal {
    InstallRefusal::Storage {
        detail: error.to_string(),
    }
}

/// What an update did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Updated {
    /// A new version, or the same through another channel, is installed and running.
    Changed(RegistryInstall),
    /// What is installed is what the Registry offers through the channel asked for.
    UpToDate(RegistryInstall),
}

/// The Providers installed from the ACP Registry, and the Registry itself.
#[derive(Clone)]
pub struct AcpInstalls {
    inner: Arc<Inner>,
}

struct Inner {
    data_dir: PathBuf,
    registry: ProviderRegistry,
    http: RegistryHttp,
    fetcher: RegistryFetcher,
    platform: Option<Platform>,
    toolchain: ToolchainLookup,
    download_timeout: Duration,
    most_download_bytes: u64,
    installs: Mutex<Installs>,
    /// The IDs an install, update, uninstall or sweep is at work on.
    busy: Mutex<HashSet<String>>,
}

/// Where the ACP Registry is read from and every bound its reads and downloads keep, each
/// injectable so a test stands a fixture server in for the Registry at millisecond scale.
#[derive(Clone)]
pub struct AcpRegistryAccess {
    /// The manifest's and the quarantine list's URLs, where not the Registry's own.
    urls: Option<(String, String)>,
    /// Whether plain HTTP from loopback is fetched too, for a test's fixture server.
    loopback_fixtures: bool,
    ttl: Duration,
    fetch_timeout: Duration,
    download_timeout: Duration,
    most_download_bytes: u64,
    platform: Option<Platform>,
    toolchain: ToolchainLookup,
}

impl std::fmt::Debug for AcpRegistryAccess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AcpRegistryAccess")
            .field("urls", &self.urls)
            .field("loopback_fixtures", &self.loopback_fixtures)
            .field("ttl", &self.ttl)
            .field("fetch_timeout", &self.fetch_timeout)
            .field("download_timeout", &self.download_timeout)
            .field("most_download_bytes", &self.most_download_bytes)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

impl Default for AcpRegistryAccess {
    fn default() -> Self {
        Self {
            urls: None,
            loopback_fixtures: false,
            ttl: super::fetch::CACHE_TTL,
            fetch_timeout: super::fetch::FETCH_TIMEOUT,
            download_timeout: DOWNLOAD_TIMEOUT,
            most_download_bytes: MOST_DOWNLOAD_BYTES,
            platform: Platform::current(),
            toolchain: Arc::new(toolchain_installed),
        }
    }
}

impl AcpRegistryAccess {
    /// Reads the Registry's manifest and quarantine list from these URLs.
    pub fn with_registry_urls(mut self, manifest: String, quarantine: String) -> Self {
        self.urls = Some((manifest, quarantine));
        self
    }

    /// Fetches over plain HTTP from loopback too, skipping the system's proxies, so a test's
    /// fixture server stands in for the Registry and its downloads.
    pub fn for_loopback_fixtures(mut self) -> Self {
        self.loopback_fixtures = true;
        self
    }

    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    pub fn with_fetch_timeout(mut self, timeout: Duration) -> Self {
        self.fetch_timeout = timeout;
        self
    }

    pub fn with_download_timeout(mut self, timeout: Duration) -> Self {
        self.download_timeout = timeout;
        self
    }

    pub fn with_most_download_bytes(mut self, bytes: u64) -> Self {
        self.most_download_bytes = bytes;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_platform(mut self, platform: Option<Platform>) -> Self {
        self.platform = platform;
        self
    }

    /// Answers whether `npx` or `uvx` is there to launch through.
    pub fn with_toolchain_lookup(mut self, toolchain: ToolchainLookup) -> Self {
        self.toolchain = toolchain;
        self
    }
}

/// Builds an [`AcpInstalls`].
pub struct AcpInstallsBuilder {
    data_dir: PathBuf,
    registry: ProviderRegistry,
    access: AcpRegistryAccess,
}

impl AcpInstallsBuilder {
    /// Reads the Registry and downloads from it as `access` says.
    pub fn with_access(mut self, access: AcpRegistryAccess) -> Self {
        self.access = access;
        self
    }

    pub fn with_registry_urls(self, manifest: String, quarantine: String) -> Self {
        self.map(|access| access.with_registry_urls(manifest, quarantine))
    }

    pub fn for_loopback_fixtures(self) -> Self {
        self.map(AcpRegistryAccess::for_loopback_fixtures)
    }

    pub fn with_cache_ttl(self, ttl: Duration) -> Self {
        self.map(|access| access.with_cache_ttl(ttl))
    }

    pub fn with_fetch_timeout(self, timeout: Duration) -> Self {
        self.map(|access| access.with_fetch_timeout(timeout))
    }

    pub fn with_download_timeout(self, timeout: Duration) -> Self {
        self.map(|access| access.with_download_timeout(timeout))
    }

    #[cfg(test)]
    pub(crate) fn with_platform(self, platform: Option<Platform>) -> Self {
        self.map(|access| access.with_platform(platform))
    }

    pub fn with_toolchain_lookup(self, toolchain: ToolchainLookup) -> Self {
        self.map(|access| access.with_toolchain_lookup(toolchain))
    }

    fn map(mut self, change: impl FnOnce(AcpRegistryAccess) -> AcpRegistryAccess) -> Self {
        self.access = change(self.access);
        self
    }

    pub fn build(self) -> AcpInstalls {
        let access = self.access;
        let http = if access.loopback_fixtures {
            RegistryHttp::for_loopback_fixtures()
        } else {
            RegistryHttp::new()
        };
        let mut fetcher = RegistryFetcher::new(http.clone(), &self.data_dir)
            .with_ttl(access.ttl)
            .with_timeout(access.fetch_timeout);
        if let Some((manifest, quarantine)) = access.urls {
            fetcher = fetcher.with_urls(manifest, quarantine);
        }
        AcpInstalls {
            inner: Arc::new(Inner {
                data_dir: self.data_dir,
                registry: self.registry,
                http,
                fetcher,
                platform: access.platform,
                toolchain: access.toolchain,
                download_timeout: access.download_timeout,
                most_download_bytes: access.most_download_bytes,
                installs: Mutex::new(Installs::default()),
                busy: Mutex::new(HashSet::new()),
            }),
        }
    }
}

/// Whether `toolchain` resolves as a launch of it would, through `PATH` and, on Windows,
/// `PATHEXT`, spawning nothing.
fn toolchain_installed(toolchain: &str) -> bool {
    let spec = crate::provider::harness::HarnessSpec {
        executable: toolchain.into(),
        args: Vec::new(),
        name: toolchain.to_owned(),
        cwd: None,
        env: Vec::new(),
        install_fix: std::borrow::Cow::Borrowed(""),
    };
    crate::provider::harness::find_installed(&spec).is_ok()
}

/// One install, update, uninstall or sweep at work on a Provider, which no other may begin
/// on it until this is dropped.
pub(crate) struct Held {
    installs: AcpInstalls,
    id: String,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.installs.lock_busy().remove(&self.id);
    }
}

impl AcpInstalls {
    /// Installs kept under `data_dir`, offered to `registry`. Nothing is read or fetched until
    /// asked for.
    pub fn builder(data_dir: &Path, registry: ProviderRegistry) -> AcpInstallsBuilder {
        AcpInstallsBuilder {
            data_dir: data_dir.to_owned(),
            registry,
            access: AcpRegistryAccess::default(),
        }
    }

    fn lock_installs(&self) -> std::sync::MutexGuard<'_, Installs> {
        self.inner
            .installs
            .lock()
            .expect("ACP installs lock is not poisoned")
    }

    fn lock_busy(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.inner
            .busy
            .lock()
            .expect("ACP installs busy lock is not poisoned")
    }

    /// Reads what `acp-providers.json` records and offers each install the registry, as the
    /// Server starts. An install recorded that could launch nothing safely is passed over.
    pub fn adopt_installed(&self) {
        let installs = Installs::load(&self.inner.data_dir);
        for (id, record) in &installs.providers {
            self.offer(id, record);
        }
        *self.lock_installs() = installs;
    }

    fn offer(&self, id: &str, record: &InstallRecord) {
        let provider_id = ProviderId::new(id.to_owned());
        match record.provider(&provider_id, &self.inner.data_dir) {
            Some(provider) => self.inner.registry.offer(provider),
            None => tracing::warn!(
                provider = id,
                "what is recorded installed from the ACP Registry cannot be launched"
            ),
        }
    }

    /// Holds `id` for one install, update, uninstall or sweep, or refuses where another is
    /// at work on it.
    pub(crate) fn hold(&self, id: &ProviderId) -> Result<Held, InstallRefusal> {
        self.hold_named(id.as_str())
            .ok_or_else(|| InstallRefusal::Busy {
                provider: id.clone(),
            })
    }

    fn hold_named(&self, id: &str) -> Option<Held> {
        self.lock_busy().insert(id.to_owned()).then(|| Held {
            installs: self.clone(),
            id: id.to_owned(),
        })
    }

    /// Whether `id` is installed from the Registry.
    pub fn is_installed(&self, id: &ProviderId) -> bool {
        self.lock_installs().providers.contains_key(id.as_str())
    }

    /// Every install, beside the newer version the Registry offered when last read. Reads
    /// nothing from the network.
    pub fn installed(&self) -> Vec<RegistryInstall> {
        let cached = self.inner.fetcher.cached();
        self.lock_installs()
            .providers
            .iter()
            .map(|(id, record)| {
                let offered = cached.as_ref().and_then(|fetched| {
                    fetched
                        .manifest
                        .entry(&ProviderId::new(id.clone()))
                        .map(|entry| entry.version.clone())
                });
                record.view(id, offered)
            })
            .collect()
    }

    /// The Registry's catalog as this machine may install from it, read afresh where what was
    /// read last is too old or `refresh` asks.
    pub async fn catalog(&self, refresh: bool) -> Result<RegistryCatalog, RegistryUnreachable> {
        let fetched = self.inner.fetcher.read(refresh).await?;
        Ok(self.catalog_of(&fetched))
    }

    fn catalog_of(&self, fetched: &Fetched) -> RegistryCatalog {
        let installs = self.lock_installs();
        let entries = fetched
            .manifest
            .entries
            .iter()
            .filter(|entry| self.installable(entry, &installs))
            .map(|entry| {
                let available_channels = entry.available_channels(self.inner.platform);
                RegistryCatalogEntry {
                    id: entry.id(),
                    name: entry.name.clone(),
                    version: entry.version.clone(),
                    description: entry.description.clone(),
                    website: entry.website.clone(),
                    repository: entry.repository.clone(),
                    default_channel: available_channels.first().copied(),
                    platform_supported: !available_channels.is_empty(),
                    available_channels,
                    quarantine_reason: fetched.quarantine.get(&entry.id).cloned(),
                    installed_version: installs
                        .providers
                        .get(&entry.id)
                        .map(|record| record.version.clone()),
                }
            })
            .collect();
        RegistryCatalog {
            entries,
            stale: fetched.stale,
            fetched_at_millis: fetched.fetched_at_millis,
        }
    }

    /// Whether the catalog offers `entry`: never a Native Provider's counterpart, and a
    /// compatibility alias only where it is the one installed.
    fn installable(&self, entry: &Entry, installs: &Installs) -> bool {
        !entry.counterpart_of_a_native_provider()
            && (!entry.legacy_alias() || installs.providers.contains_key(&entry.id))
    }

    /// Installs `id` from the Registry through the channel `request` names, else the one
    /// preferred, and offers it to the registry. A channel the user names is kept to by every
    /// update after.
    pub async fn install(
        &self,
        id: &ProviderId,
        request: RegistryInstallRequest,
    ) -> Result<RegistryInstall, InstallRefusal> {
        let _held = self.hold(id)?;
        if self.is_installed(id) {
            return Err(InstallRefusal::AlreadyInstalled {
                provider: id.clone(),
            });
        }
        let fetched = self
            .inner
            .fetcher
            .read(false)
            .await
            .map_err(InstallRefusal::Registry)?;
        let entry = {
            let installs = self.lock_installs();
            fetched
                .manifest
                .entry(id)
                .filter(|entry| self.installable(entry, &installs))
                .cloned()
        }
        .ok_or_else(|| InstallRefusal::NotOffered {
            provider: id.clone(),
        })?;
        let available = entry.available_channels(self.inner.platform);
        let channel = match request.channel {
            Some(channel) if available.contains(&channel) => channel,
            Some(channel) => {
                return Err(InstallRefusal::ChannelUnavailable { channel, available });
            }
            None => *available
                .first()
                .ok_or_else(|| InstallRefusal::PlatformUnsupported {
                    provider: id.clone(),
                })?,
        };
        let record = self
            .prepare(&entry, channel, request.channel.is_some())
            .await?;
        self.put_in_force(id, record)
    }

    /// Updates `id` to what the Registry offers now: through the channel `request` names,
    /// else the one the user chose before, else the one preferred. The new version is
    /// installed beside the old, then put in force: a session idle on the old one lets its
    /// process go, one at work drains its Turn there, and the old version is swept once
    /// nothing runs from it.
    pub async fn update(
        &self,
        id: &ProviderId,
        request: RegistryInstallRequest,
    ) -> Result<Updated, InstallRefusal> {
        let _held = self.hold(id)?;
        let current = self
            .lock_installs()
            .providers
            .get(id.as_str())
            .cloned()
            .ok_or_else(|| InstallRefusal::NotInstalled {
                provider: id.clone(),
            })?;
        let fetched = self
            .inner
            .fetcher
            .read(false)
            .await
            .map_err(InstallRefusal::Registry)?;
        let entry =
            fetched
                .manifest
                .entry(id)
                .cloned()
                .ok_or_else(|| InstallRefusal::NotOffered {
                    provider: id.clone(),
                })?;
        let available = entry.available_channels(self.inner.platform);
        let (channel, pinned) = match request.channel {
            Some(channel) if available.contains(&channel) => (channel, true),
            Some(channel) => {
                return Err(InstallRefusal::ChannelUnavailable { channel, available });
            }
            None if current.channel_pinned => {
                if !available.contains(&current.channel) {
                    return Err(InstallRefusal::StickyChannelDropped {
                        channel: current.channel,
                        available,
                    });
                }
                (current.channel, true)
            }
            None => (
                *available
                    .first()
                    .ok_or_else(|| InstallRefusal::PlatformUnsupported {
                        provider: id.clone(),
                    })?,
                false,
            ),
        };
        if entry.version == current.version && channel == current.channel {
            if pinned != current.channel_pinned {
                let record = InstallRecord {
                    channel_pinned: pinned,
                    ..current
                };
                return self.record(id, record).map(Updated::UpToDate);
            }
            return Ok(Updated::UpToDate(current.view(id.as_str(), None)));
        }
        let record = self.prepare(&entry, channel, pinned).await?;
        self.put_in_force(id, record).map(Updated::Changed)
    }

    /// Records `record` as `id`'s install, answering how the API reads it.
    fn record(
        &self,
        id: &ProviderId,
        record: InstallRecord,
    ) -> Result<RegistryInstall, InstallRefusal> {
        let mut installs = self.lock_installs();
        let mut changed = installs.clone();
        changed
            .providers
            .insert(id.as_str().to_owned(), record.clone());
        changed.save(&self.inner.data_dir).map_err(storage)?;
        *installs = changed;
        Ok(record.view(id.as_str(), None))
    }

    /// Records `record` as `id`'s install and offers it to the registry, which retires
    /// whatever ran of it before.
    fn put_in_force(
        &self,
        id: &ProviderId,
        record: InstallRecord,
    ) -> Result<RegistryInstall, InstallRefusal> {
        let view = self.record(id, record.clone())?;
        self.offer(id.as_str(), &record);
        Ok(view)
    }

    /// Makes `channel` of `entry` ready to launch, answering the record of it.
    async fn prepare(
        &self,
        entry: &Entry,
        channel: AcpChannel,
        pinned: bool,
    ) -> Result<InstallRecord, InstallRefusal> {
        let (command, args, env, checksum_verified) = match channel {
            AcpChannel::Binary => {
                let target = entry.binary_for(self.inner.platform).ok_or_else(|| {
                    InstallRefusal::PlatformUnsupported {
                        provider: entry.id(),
                    }
                })?;
                let (command, verified) = self.install_binary(entry, target).await?;
                (
                    command,
                    target.args.clone(),
                    sanitized_env(&target.env),
                    Some(verified),
                )
            }
            AcpChannel::Npx | AcpChannel::Uvx => {
                let package = match channel {
                    AcpChannel::Npx => entry.distribution.npx.as_ref(),
                    _ => entry.distribution.uvx.as_ref(),
                }
                .ok_or_else(|| InstallRefusal::ChannelUnavailable {
                    channel,
                    available: entry.available_channels(self.inner.platform),
                })?;
                let toolchain = channel.as_str();
                if !(self.inner.toolchain)(toolchain) {
                    return Err(InstallRefusal::ToolchainMissing {
                        channel,
                        fix: crate::provider::acp::toolchain_install_fix(
                            &entry.name,
                            toolchain.as_ref(),
                        )
                        .unwrap_or_else(|| format!("install {toolchain}")),
                    });
                }
                let leading = match channel {
                    AcpChannel::Npx => vec!["--yes".to_owned(), package.package.clone()],
                    _ => vec![package.package.clone()],
                };
                (
                    toolchain.to_owned(),
                    leading
                        .into_iter()
                        .chain(package.args.iter().cloned())
                        .collect(),
                    sanitized_env(&package.env),
                    None,
                )
            }
        };
        Ok(InstallRecord {
            name: entry.name.clone(),
            version: entry.version.clone(),
            channel,
            channel_pinned: pinned,
            command,
            args,
            env,
            checksum_verified,
        })
    }

    /// Downloads `target`'s archive, verifies it where the Registry published its digest, and
    /// unpacks it through a staging directory into its version's own. Answers the executable
    /// as it is recorded, and whether the download was verified.
    async fn install_binary(
        &self,
        entry: &Entry,
        target: &super::manifest::BinaryTarget,
    ) -> Result<(String, bool), InstallRefusal> {
        if !safe_version(&entry.version) {
            return Err(InstallRefusal::MalformedVersion {
                version: entry.version.clone(),
            });
        }
        let command = relative_command(&target.cmd).ok_or_else(|| {
            InstallRefusal::Unpack(UnpackFailure::MalformedCommand(target.cmd.clone()))
        })?;
        let url = Url::parse(&target.archive)
            .ok()
            .filter(|url| self.inner.http.admits(url))
            .ok_or_else(|| InstallRefusal::InsecureDownload {
                url: target.archive.clone(),
            })?;
        let kind = unpack::archive_kind(&url).map_err(InstallRefusal::Unpack)?;
        let expected = target
            .sha256
            .as_deref()
            .map(|digest| digest.trim().to_ascii_lowercase())
            .filter(|digest| !digest.is_empty());

        let provider = provider_directory(&self.inner.data_dir, &entry.id);
        let version = version_directory(&self.inner.data_dir, &entry.id, &entry.version);
        if version.exists() {
            if self.runs_from(&version) {
                return Err(InstallRefusal::VersionInUse {
                    version: entry.version.clone(),
                });
            }
            remove_path(&version).map_err(storage)?;
        }
        let staging = provider.join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&staging).map_err(storage)?;
        let staged = async {
            let download = staging.join("download");
            let digest = self.download(url, &download).await?;
            if let Some(expected) = &expected
                && *expected != digest
            {
                return Err(InstallRefusal::ChecksumMismatch);
            }
            let unpacked = staging.join("unpacked");
            std::fs::create_dir(&unpacked).map_err(storage)?;
            let (into, relative) = (unpacked.clone(), command.clone());
            tokio::task::spawn_blocking(move || unpack::unpack(kind, &download, &into, &relative))
                .await
                .map_err(storage)?
                .map_err(InstallRefusal::Unpack)?;
            std::fs::rename(&unpacked, &version).map_err(storage)?;
            Ok(())
        }
        .await;
        if let Err(error) = std::fs::remove_dir_all(&staging) {
            tracing::debug!(
                ?staging,
                "could not remove an install's staging directory: {error}"
            );
        }
        staged?;
        Ok((command_key(&command), expected.is_some()))
    }

    /// Downloads `url` into `to`, answering the SHA-256 of what it downloaded, in hex.
    async fn download(&self, url: Url, to: &Path) -> Result<String, InstallRefusal> {
        let failed = |detail: String| InstallRefusal::Download { detail };
        let client = self.inner.http.client().await.map_err(failed)?;
        let most = self.inner.most_download_bytes;
        let fetch = async {
            let mut response = client
                .get(url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| failed(error.to_string()))?;
            let mut file = std::fs::File::create(to).map_err(storage)?;
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            let mut total = 0_u64;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| failed(error.to_string()))?
            {
                total = total.saturating_add(chunk.len() as u64);
                if total > most {
                    return Err(failed(format!("it is larger than {most} bytes")));
                }
                digest.update(&chunk);
                file.write_all(&chunk).map_err(storage)?;
            }
            file.sync_all().map_err(storage)?;
            Ok(hex(digest.finish().as_ref()))
        };
        tokio::time::timeout(self.inner.download_timeout, fetch)
            .await
            .unwrap_or_else(|_| Err(failed("it did not finish in time".to_owned())))
    }

    /// Whether anything may still run from `directory`: a launch hosted or retired but held.
    fn runs_from(&self, directory: &Path) -> bool {
        self.inner
            .registry
            .launches_in_use()
            .iter()
            .filter(|provider| provider.source() == ProviderSource::Registry)
            .any(|provider| Path::new(provider.command()).starts_with(directory))
    }

    /// Forgets `held`'s install: its record goes, and its directory with every version in
    /// it, where nothing still holds it open; whatever cannot be removed now is swept later.
    /// Answers whether anything was installed. Withdraw it from the registry first.
    pub(crate) fn forget(&self, held: &Held) -> Result<bool, InstallRefusal> {
        {
            let mut installs = self.lock_installs();
            if !installs.providers.contains_key(&held.id) {
                return Ok(false);
            }
            let mut changed = installs.clone();
            changed.providers.remove(&held.id);
            changed.save(&self.inner.data_dir).map_err(storage)?;
            *installs = changed;
        }
        let directory = provider_directory(&self.inner.data_dir, &held.id);
        if directory.exists()
            && let Err(error) = std::fs::remove_dir_all(&directory)
        {
            tracing::debug!(
                ?directory,
                "an uninstalled provider's files are still in use, and will be swept: {error}"
            );
        }
        Ok(true)
    }

    /// Removes everything under `acp-providers/` nothing needs: each version no install
    /// records and nothing runs from, each staging directory an interrupted install left, and
    /// each Provider's directory left empty with nothing installed. A Provider an install,
    /// update or uninstall is at work on is passed over.
    pub fn sweep(&self) {
        let root = self.inner.data_dir.join(INSTALLS_DIRECTORY);
        let Ok(providers) = std::fs::read_dir(&root) else {
            return;
        };
        let in_use = self
            .inner
            .registry
            .launches_in_use()
            .into_iter()
            .filter(|provider| provider.source() == ProviderSource::Registry)
            .map(|provider| PathBuf::from(provider.command()))
            .collect::<Vec<_>>();
        for provider in providers.flatten() {
            let Ok(id) = provider.file_name().into_string() else {
                continue;
            };
            if !provider.path().is_dir() {
                continue;
            }
            let Some(_held) = self.hold_named(&id) else {
                continue;
            };
            let recorded = self
                .lock_installs()
                .providers
                .get(&id)
                .map(|record| (record.channel, record.version.clone()));
            let Ok(children) = std::fs::read_dir(provider.path()) else {
                continue;
            };
            for child in children.flatten() {
                let name = child.file_name();
                let name = name.to_string_lossy();
                let staging = name.starts_with(STAGING_PREFIX);
                let keep = !staging
                    && (recorded.as_ref().is_some_and(|(channel, version)| {
                        *channel == AcpChannel::Binary && *version == name
                    }) || in_use
                        .iter()
                        .any(|command| command.starts_with(child.path())));
                if keep {
                    continue;
                }
                if let Err(error) = remove_path(&child.path()) {
                    tracing::debug!(path = ?child.path(), "could not sweep an ACP install: {error}");
                }
            }
            if recorded.is_none() {
                // Removed only where empty, which the sweep may have left it.
                let _ = std::fs::remove_dir(provider.path());
            }
        }
    }

    /// Sweeps once now, in the background, then each time the registry lets a retired runtime
    /// go, until `shutdown`: what an update or uninstall left in use is removed once nothing
    /// runs from it.
    pub fn sweep_as_runtimes_are_let_go(&self, mut shutdown: watch::Receiver<bool>) {
        let mut let_go = self.inner.registry.subscribe_let_go();
        let installs = self.clone();
        tokio::spawn(async move {
            loop {
                let sweeping = installs.clone();
                if tokio::task::spawn_blocking(move || sweeping.sweep())
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    changed = let_go.changed() => if changed.is_err() { break },
                }
                if *shutdown.borrow() {
                    break;
                }
            }
        });
    }
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    if path.is_dir() && !path.is_symlink() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}
