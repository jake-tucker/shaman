//! [`AcpInstalls`]: browsing the ACP Registry, and installing, updating and forgetting the
//! Providers installed from it, which it offers the [`ProviderRegistry`] as it does.

use std::{
    collections::{BTreeMap, HashSet},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::Url;
use tokio::sync::watch;

use crate::{
    clock::ServerClock,
    protocol::{
        AcpChannel, ProviderId, ProviderSource, RegistryCatalog, RegistryCatalogEntry,
        RegistryInstall, RegistryInstallRequest,
    },
    provider::ProviderRegistry,
};

use super::{
    Entry, Platform, RegistryUnreachable,
    fetch::{self, FetchBounds, Fetched, RegistryFetcher},
    http::RegistryHttp,
    installs::{
        INSTALLS_DIRECTORY, InstallRecord, Installed, Installs, provider_directory, safe_version,
        version_directory,
    },
    manifest::{BinaryTarget, sanitized_env},
    unpack::{self, UnpackBounds, UnpackFailure, command_key, relative_command},
};

/// How long downloading one archive may take.
pub(crate) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// The most one archive may be: far past any the ACP Registry publishes, but short of filling
/// a disk.
pub(crate) const MOST_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// The most one archive may expand to.
pub(crate) const MOST_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// The most entries one archive may hold.
pub(crate) const MOST_ARCHIVE_ENTRIES: u64 = 200_000;
/// How long unpacking one archive may take.
pub(crate) const UNPACK_TIMEOUT: Duration = Duration::from_secs(600);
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
    InProgress { provider: ProviderId },
    /// The ACP Registry offers no Provider by this ID, or none Shaman installs: a Native
    /// Provider's counterpart, or a compatibility alias.
    NotOffered { provider: ProviderId },
    /// The Provider is already installed, and is updated rather than installed again.
    AlreadyInstalled { provider: ProviderId },
    /// The Provider is not installed from the ACP Registry.
    NotInstalled { provider: ProviderId },
    /// The channel asked for is not one the Provider may be installed through here.
    ChannelUnavailable {
        channel: AcpChannel,
        available: Vec<AcpChannel>,
    },
    /// The channel the Provider was installed through is one its newer version no longer
    /// offers here.
    StickyChannelDropped {
        channel: AcpChannel,
        available: Vec<AcpChannel>,
    },
    /// No channel the Provider offers runs on this machine.
    PlatformUnsupported { provider: ProviderId },
    /// The toolchain the channel launches through is not installed.
    ToolchainMissing { channel: AcpChannel, fix: String },
    /// The ACP Registry could not be read, and nothing read of it before is kept.
    Registry(RegistryUnreachable),
    /// The ACP Registry names a download Shaman refuses to fetch: not over HTTPS.
    InsecureDownload { url: String },
    /// The download failed.
    Download { detail: String },
    /// The download does not match the digest the ACP Registry published for it.
    ChecksumMismatch,
    /// The ACP Registry publishes a digest for the download that is no SHA-256.
    MalformedChecksum,
    /// The ACP Registry names a package its toolchain could read as an option, or that no
    /// package is spelled as.
    MalformedPackage { package: String },
    /// What was downloaded could not be unpacked safely.
    Unpack(UnpackFailure),
    /// The version to install is one something still runs from.
    VersionInUse { version: String },
    /// The ACP Registry names a version no directory may be named after.
    MalformedVersion { version: String },
    /// What is installed could not be read, so nothing is changed that would lose it.
    InstallsUnreadable { detail: String },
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
            Self::InProgress { provider } => write!(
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
            Self::MalformedChecksum => formatter.write_str(
                "the ACP registry publishes a checksum for the download that is no SHA-256, so \
                 nothing was installed",
            ),
            Self::MalformedPackage { package } => write!(
                formatter,
                "the ACP registry names a package Shaman will not run: {package}"
            ),
            Self::Unpack(failure) => failure.fmt(formatter),
            Self::VersionInUse { version } => write!(
                formatter,
                "version {version} is still in use by sessions of this provider; try again once \
                 they are idle"
            ),
            Self::MalformedVersion { version } => write!(
                formatter,
                "the ACP registry names a version Shaman cannot install: {version}"
            ),
            Self::InstallsUnreadable { detail } => write!(
                formatter,
                "Shaman cannot read what it has installed from the ACP registry \
                 (acp-providers.json), so it changes nothing until that file is fixed or \
                 removed: {detail}"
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
    /// What is installed is what the ACP Registry offers through the channel kept to.
    UpToDate(RegistryInstall),
}

/// Where the ACP Registry is read from and every bound its reads, downloads and unpacking
/// keep, each injectable so a test stands a fixture server in for it at millisecond scale.
#[derive(Clone)]
pub struct AcpRegistryAccess {
    /// The manifest's and the quarantine list's URLs, where not the ACP Registry's own.
    urls: Option<(String, String)>,
    /// Whether plain HTTP from loopback is fetched too, for a test's fixture server.
    loopback_fixtures: bool,
    ttl: Duration,
    fetch_timeout: Duration,
    most_manifest_bytes: usize,
    download_timeout: Duration,
    most_download_bytes: u64,
    unpack: UnpackBounds,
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
            .field("most_manifest_bytes", &self.most_manifest_bytes)
            .field("download_timeout", &self.download_timeout)
            .field("most_download_bytes", &self.most_download_bytes)
            .field("unpack", &self.unpack)
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

impl Default for AcpRegistryAccess {
    fn default() -> Self {
        Self {
            urls: None,
            loopback_fixtures: false,
            ttl: fetch::CACHE_TTL,
            fetch_timeout: fetch::FETCH_TIMEOUT,
            most_manifest_bytes: fetch::MOST_MANIFEST_BYTES,
            download_timeout: DOWNLOAD_TIMEOUT,
            most_download_bytes: MOST_DOWNLOAD_BYTES,
            unpack: UnpackBounds {
                most_bytes: MOST_UNPACKED_BYTES,
                most_entries: MOST_ARCHIVE_ENTRIES,
                timeout: UNPACK_TIMEOUT,
            },
            platform: Platform::current(),
            toolchain: Arc::new(toolchain_installed),
        }
    }
}

impl AcpRegistryAccess {
    /// Reads the ACP Registry's manifest and quarantine list from these URLs.
    pub fn with_registry_urls(mut self, manifest: String, quarantine: String) -> Self {
        self.urls = Some((manifest, quarantine));
        self
    }

    /// Fetches over plain HTTP from loopback too, skipping the system's proxies, so a test's
    /// fixture server stands in for the ACP Registry and its downloads.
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

    pub fn with_most_manifest_bytes(mut self, bytes: usize) -> Self {
        self.most_manifest_bytes = bytes;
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

    /// Bounds how many bytes and entries an archive may expand to, and how long unpacking it
    /// may take.
    pub fn with_unpack_bounds(
        mut self,
        most_bytes: u64,
        most_entries: u64,
        timeout: Duration,
    ) -> Self {
        self.unpack = UnpackBounds {
            most_bytes,
            most_entries,
            timeout,
        };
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

/// What is known of `acp-providers.json`.
enum Records {
    Read(Installs),
    /// It could not be read: nothing installed is offered, nothing is swept, and nothing is
    /// written that would lose what it holds.
    Unreadable(String),
}

/// The Providers installed from the ACP Registry, and the ACP Registry itself.
#[derive(Clone)]
pub struct AcpInstalls {
    inner: Arc<Inner>,
}

struct Inner {
    data_dir: PathBuf,
    provider_registry: ProviderRegistry,
    http: RegistryHttp,
    fetcher: RegistryFetcher,
    access: AcpRegistryAccess,
    records: Mutex<Records>,
    /// Held across each change of `acp-providers.json`, so no change is lost to another.
    writing: tokio::sync::Mutex<()>,
    /// The IDs an install, update, uninstall or sweep is at work on.
    in_progress: Mutex<HashSet<String>>,
}

/// One install, update, uninstall or sweep at work on a Provider, which no other may begin
/// on it until this is dropped.
pub(crate) struct Held {
    installs: AcpInstalls,
    id: String,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.installs.lock_in_progress().remove(&self.id);
    }
}

/// What preparing a channel of an entry made ready to launch.
struct Prepared {
    installed: Installed,
    args: Vec<String>,
    env: BTreeMap<String, String>,
}

impl AcpInstalls {
    /// Installs kept under `data_dir`, offered to `provider_registry`, reading the ACP
    /// Registry as `access` says and timing its cache by `clock`. Reads what is recorded
    /// installed and cached now; nothing is fetched until asked for.
    pub fn new(
        data_dir: &Path,
        provider_registry: ProviderRegistry,
        access: AcpRegistryAccess,
        clock: ServerClock,
    ) -> Self {
        let http = if access.loopback_fixtures {
            RegistryHttp::for_loopback_fixtures()
        } else {
            RegistryHttp::new()
        };
        let (manifest_url, quarantine_url) = access.urls.clone().unwrap_or_else(|| {
            (
                fetch::MANIFEST_URL.to_owned(),
                fetch::QUARANTINE_URL.to_owned(),
            )
        });
        let fetcher = RegistryFetcher::new(
            http.clone(),
            data_dir,
            FetchBounds {
                manifest_url,
                quarantine_url,
                ttl: access.ttl,
                timeout: access.fetch_timeout,
                most_manifest_bytes: access.most_manifest_bytes,
            },
            clock,
        );
        let records = match Installs::load(data_dir) {
            Ok(installs) => Records::Read(installs),
            Err(unreadable) => {
                tracing::error!(
                    "what is installed from the ACP Registry is unreadable, so none of it is \
                     offered or swept: {}",
                    unreadable.0
                );
                Records::Unreadable(unreadable.0)
            }
        };
        Self {
            inner: Arc::new(Inner {
                data_dir: data_dir.to_owned(),
                provider_registry,
                http,
                fetcher,
                access,
                records: Mutex::new(records),
                writing: tokio::sync::Mutex::new(()),
                in_progress: Mutex::new(HashSet::new()),
            }),
        }
    }

    fn lock_records(&self) -> std::sync::MutexGuard<'_, Records> {
        self.inner
            .records
            .lock()
            .expect("ACP installs lock is not poisoned")
    }

    fn lock_in_progress(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.inner
            .in_progress
            .lock()
            .expect("ACP installs in-progress lock is not poisoned")
    }

    /// Reads what is installed: nothing where it could not be read.
    fn read_installs<T>(&self, read: impl FnOnce(&Installs) -> T) -> T {
        match &*self.lock_records() {
            Records::Read(installs) => read(installs),
            Records::Unreadable(_) => read(&Installs::default()),
        }
    }

    fn record_of(&self, id: &str) -> Option<InstallRecord> {
        self.read_installs(|installs| installs.providers.get(id).cloned())
    }

    /// Offers each install recorded to the provider registry, as the Server starts. An
    /// install recorded that could launch nothing safely is passed over.
    pub fn adopt_installed(&self) {
        let installs = self.read_installs(Installs::clone);
        for (id, record) in &installs.providers {
            self.offer(id, record);
        }
    }

    fn offer(&self, id: &str, record: &InstallRecord) {
        let provider_id = ProviderId::new(id.to_owned());
        match record.provider(&provider_id, &self.inner.data_dir) {
            Some(provider) => self.inner.provider_registry.offer(provider),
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
            .ok_or_else(|| InstallRefusal::InProgress {
                provider: id.clone(),
            })
    }

    fn hold_named(&self, id: &str) -> Option<Held> {
        self.lock_in_progress().insert(id.to_owned()).then(|| Held {
            installs: self.clone(),
            id: id.to_owned(),
        })
    }

    /// Whether `id` is installed from the ACP Registry.
    pub fn is_installed(&self, id: &ProviderId) -> bool {
        self.record_of(id.as_str()).is_some()
    }

    /// Every install, beside the newer version the ACP Registry offered when last read.
    /// Reads nothing from the network.
    pub fn installed(&self) -> Vec<RegistryInstall> {
        let cached = self.inner.fetcher.cached();
        self.read_installs(|installs| {
            installs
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
        })
    }

    /// The ACP Registry's catalog as this machine may install from it, read afresh where what
    /// was read last is too old or `refresh` asks.
    pub async fn catalog(&self, refresh: bool) -> Result<RegistryCatalog, RegistryUnreachable> {
        let fetched = self.inner.fetcher.read(refresh).await?;
        Ok(self.catalog_of(&fetched))
    }

    fn catalog_of(&self, fetched: &Fetched) -> RegistryCatalog {
        let platform = self.inner.access.platform;
        let entries = self.read_installs(|installs| {
            fetched
                .manifest
                .entries
                .iter()
                .filter(|entry| installable(entry, installs))
                .map(|entry| {
                    let available_channels = entry.available_channels(platform);
                    let checksum_published = entry
                        .binary_for(platform)
                        .filter(|_| available_channels.contains(&AcpChannel::Binary))
                        .map(|target| target.sha256.is_some());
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
                        checksum_published,
                    }
                })
                .collect()
        });
        RegistryCatalog {
            entries,
            stale: fetched.stale,
            fetched_at_millis: fetched.fetched_at_millis,
        }
    }

    /// The channel to install `entry` through: the one `requested`, else the one `kept` from
    /// the install before, else the one preferred here.
    fn channel_for(
        &self,
        entry: &Entry,
        requested: Option<AcpChannel>,
        kept: Option<AcpChannel>,
    ) -> Result<AcpChannel, InstallRefusal> {
        let available = entry.available_channels(self.inner.access.platform);
        match (requested, kept) {
            (Some(channel), _) if available.contains(&channel) => Ok(channel),
            (Some(channel), _) => Err(InstallRefusal::ChannelUnavailable { channel, available }),
            (None, Some(channel)) if available.contains(&channel) => Ok(channel),
            (None, Some(channel)) => {
                Err(InstallRefusal::StickyChannelDropped { channel, available })
            }
            (None, None) => {
                available
                    .first()
                    .copied()
                    .ok_or_else(|| InstallRefusal::PlatformUnsupported {
                        provider: entry.id(),
                    })
            }
        }
    }

    /// Installs `id` from the ACP Registry through the channel `request` names, else the one
    /// preferred, and offers it to the provider registry. Every update after keeps to the
    /// channel it was installed through.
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
        let entry = self
            .read_installs(|installs| {
                fetched
                    .manifest
                    .entry(id)
                    .filter(|entry| installable(entry, installs))
                    .cloned()
            })
            .ok_or_else(|| InstallRefusal::NotOffered {
                provider: id.clone(),
            })?;
        let channel = self.channel_for(&entry, request.channel, None)?;
        let prepared = self.prepare(&entry, channel).await?;
        self.put_in_force(id, &entry, prepared).await
    }

    /// Updates `id` to what the ACP Registry offers now, through the channel `request` names,
    /// else the one it was installed through. The new version is installed beside the old,
    /// then put in force: a session idle on the old one lets its process go, one at work
    /// drains its Turn there, and the old version is swept once nothing runs from it.
    pub async fn update(
        &self,
        id: &ProviderId,
        request: RegistryInstallRequest,
    ) -> Result<Updated, InstallRefusal> {
        let _held = self.hold(id)?;
        let current = self
            .record_of(id.as_str())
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
        let kept = current.installed.channel();
        let channel = self.channel_for(&entry, request.channel, Some(kept))?;
        if entry.version == current.version && channel == kept {
            return Ok(Updated::UpToDate(current.view(id.as_str(), None)));
        }
        let prepared = self.prepare(&entry, channel).await?;
        self.put_in_force(id, &entry, prepared)
            .await
            .map(Updated::Changed)
    }

    /// Writes `change` of `id`'s install to `acp-providers.json`, off the async runtime and
    /// after any change before it, then holds it: `None` forgets it.
    async fn record(&self, id: &str, change: Option<InstallRecord>) -> Result<(), InstallRefusal> {
        let _writing = self.inner.writing.lock().await;
        let mut changed = match &*self.lock_records() {
            Records::Read(installs) => installs.clone(),
            Records::Unreadable(detail) => {
                return Err(InstallRefusal::InstallsUnreadable {
                    detail: detail.clone(),
                });
            }
        };
        match change {
            Some(record) => changed.providers.insert(id.to_owned(), record),
            None => changed.providers.remove(id),
        };
        let (saving, data_dir) = (changed.clone(), self.inner.data_dir.clone());
        tokio::task::spawn_blocking(move || saving.save(&data_dir))
            .await
            .map_err(storage)?
            .map_err(storage)?;
        *self.lock_records() = Records::Read(changed);
        Ok(())
    }

    /// Records what `prepared` made of `entry` as `id`'s install and offers it to the
    /// provider registry, which retires whatever ran of it before.
    async fn put_in_force(
        &self,
        id: &ProviderId,
        entry: &Entry,
        prepared: Prepared,
    ) -> Result<RegistryInstall, InstallRefusal> {
        let record = InstallRecord {
            name: entry.name.clone(),
            version: entry.version.clone(),
            installed: prepared.installed,
            args: prepared.args,
            env: prepared.env,
        };
        self.record(id.as_str(), Some(record.clone())).await?;
        self.offer(id.as_str(), &record);
        Ok(record.view(id.as_str(), None))
    }

    /// Makes `channel` of `entry` ready to launch.
    async fn prepare(
        &self,
        entry: &Entry,
        channel: AcpChannel,
    ) -> Result<Prepared, InstallRefusal> {
        let platform = self.inner.access.platform;
        if channel == AcpChannel::Binary {
            let target =
                entry
                    .binary_for(platform)
                    .ok_or_else(|| InstallRefusal::PlatformUnsupported {
                        provider: entry.id(),
                    })?;
            let installed = self.install_binary(entry, target).await?;
            return Ok(Prepared {
                installed,
                args: target.args.clone(),
                env: sanitized_env(&target.env),
            });
        }
        let package = match channel {
            AcpChannel::Npx => entry.distribution.npx.as_ref(),
            _ => entry.distribution.uvx.as_ref(),
        }
        .ok_or_else(|| InstallRefusal::ChannelUnavailable {
            channel,
            available: entry.available_channels(platform),
        })?;
        let spec = package
            .spec(channel)
            .ok_or_else(|| InstallRefusal::MalformedPackage {
                package: package.package.clone(),
            })?
            .to_owned();
        let toolchain = channel.as_str();
        if !(self.inner.access.toolchain)(toolchain) {
            return Err(InstallRefusal::ToolchainMissing {
                channel,
                fix: crate::provider::acp::toolchain_install_fix(&entry.name, toolchain.as_ref())
                    .unwrap_or_else(|| format!("install {toolchain}")),
            });
        }
        let installed = match channel {
            AcpChannel::Npx => Installed::Npx { package: spec },
            _ => Installed::Uvx { package: spec },
        };
        Ok(Prepared {
            installed,
            args: package.args.clone(),
            env: sanitized_env(&package.env),
        })
    }

    /// Downloads `target`'s archive, verifies it where the ACP Registry published its digest,
    /// and unpacks it through a staging directory into its version's own.
    async fn install_binary(
        &self,
        entry: &Entry,
        target: &BinaryTarget,
    ) -> Result<Installed, InstallRefusal> {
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
        // A digest published is checked, and one published blank or malformed refuses the
        // install rather than passing for none.
        let expected = match target.sha256.as_deref().map(str::trim) {
            None => None,
            Some(digest)
                if digest.len() == 64 && digest.chars().all(|digit| digit.is_ascii_hexdigit()) =>
            {
                Some(digest.to_ascii_lowercase())
            }
            Some(_) => return Err(InstallRefusal::MalformedChecksum),
        };

        let provider = provider_directory(&self.inner.data_dir, &entry.id);
        let version = version_directory(&self.inner.data_dir, &entry.id, &entry.version);
        if self.runs_from(&version) {
            return Err(InstallRefusal::VersionInUse {
                version: entry.version.clone(),
            });
        }
        let staging = provider.join(format!("{STAGING_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        blocking({
            let (version, staging) = (version.clone(), staging.clone());
            move || {
                if version.exists() {
                    remove_path(&version)?;
                }
                std::fs::create_dir_all(&staging)
            }
        })
        .await?;
        let staged = async {
            let download = staging.join("download");
            let digest = self.download(url, download.clone()).await?;
            if let Some(expected) = &expected
                && *expected != digest
            {
                return Err(InstallRefusal::ChecksumMismatch);
            }
            let (unpacked, relative, version, bounds) = (
                staging.join("unpacked"),
                command.clone(),
                version.clone(),
                self.inner.access.unpack,
            );
            tokio::task::spawn_blocking(move || {
                std::fs::create_dir(&unpacked).map_err(storage)?;
                unpack::unpack(kind, &download, &unpacked, &relative, bounds)
                    .map_err(InstallRefusal::Unpack)?;
                std::fs::rename(&unpacked, &version).map_err(storage)
            })
            .await
            .map_err(storage)?
        }
        .await;
        let removing = staging.clone();
        if let Err(error) = blocking(move || std::fs::remove_dir_all(&removing)).await {
            tracing::debug!(
                ?staging,
                "could not remove an install's staging directory: {error}"
            );
        }
        staged?;
        Ok(Installed::Binary {
            executable: command_key(&command),
            checksum_verified: expected.is_some(),
        })
    }

    /// Downloads `url` into `to`, answering the SHA-256 of what it downloaded, in hex. What
    /// arrives is written and hashed off the async runtime.
    async fn download(&self, url: Url, to: PathBuf) -> Result<String, InstallRefusal> {
        let failed = |detail: String| InstallRefusal::Download { detail };
        let client = self.inner.http.client().await.map_err(failed)?;
        let most = self.inner.access.most_download_bytes;
        let (chunks, mut arriving) = tokio::sync::mpsc::channel::<bytes::Bytes>(16);
        let writer = tokio::task::spawn_blocking(move || -> Result<String, InstallRefusal> {
            let mut file = std::fs::File::create(&to).map_err(storage)?;
            let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
            while let Some(chunk) = arriving.blocking_recv() {
                digest.update(&chunk);
                file.write_all(&chunk).map_err(storage)?;
            }
            file.sync_all().map_err(storage)?;
            Ok(hex(digest.finish().as_ref()))
        });
        let fetch = async {
            let chunks = chunks;
            let mut response = client
                .get(url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| {
                    if crate::outbound_tls::untrusted_certificate(&error) {
                        failed(
                            "the download server's certificate is not one this machine's trust \
                             store trusts"
                                .to_owned(),
                        )
                    } else {
                        failed(error.to_string())
                    }
                })?;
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
                if chunks.send(chunk).await.is_err() {
                    // The writer stopped, and says why.
                    break;
                }
            }
            Ok(())
        };
        let fetched = tokio::time::timeout(self.inner.access.download_timeout, fetch)
            .await
            .unwrap_or_else(|_| Err(failed("it did not finish in time".to_owned())));
        let written = writer.await.map_err(storage)?;
        fetched?;
        written
    }

    /// The commands of every launch from the ACP Registry something may still run on.
    fn registry_launch_commands(&self) -> Vec<PathBuf> {
        self.inner
            .provider_registry
            .launches_in_use()
            .into_iter()
            .filter(|provider| provider.source() == ProviderSource::Registry)
            .map(|provider| PathBuf::from(provider.command()))
            .collect()
    }

    /// Whether anything may still run from `directory`.
    fn runs_from(&self, directory: &Path) -> bool {
        self.registry_launch_commands()
            .iter()
            .any(|command| command.starts_with(directory))
    }

    /// Forgets `held`'s install: its record goes, and every version nothing runs from; a
    /// version a Turn still drains on stays until the sweep after it is let go. Answers
    /// whether anything was installed. Withdraw it from the provider registry first.
    pub(crate) async fn forget(&self, held: &Held) -> Result<bool, InstallRefusal> {
        if self.record_of(&held.id).is_none() {
            return Ok(false);
        }
        self.record(&held.id, None).await?;
        let directory = provider_directory(&self.inner.data_dir, &held.id);
        let in_use = self.registry_launch_commands();
        if let Err(error) = blocking(move || {
            clear_provider_directory(&directory, None, &in_use);
            Ok(())
        })
        .await
        {
            tracing::debug!("could not remove an uninstalled provider's files: {error}");
        }
        Ok(true)
    }

    /// Removes everything under `acp-providers/` nothing needs: each version no install
    /// records and nothing runs from, each staging directory an interrupted install left, and
    /// each Provider's directory left empty with nothing installed. A Provider an install,
    /// update or uninstall is at work on is passed over, and nothing is swept at all while
    /// what is installed cannot be read.
    pub fn sweep(&self) {
        if matches!(&*self.lock_records(), Records::Unreadable(_)) {
            tracing::debug!("nothing installed from the ACP Registry is swept while unreadable");
            return;
        }
        let root = self.inner.data_dir.join(INSTALLS_DIRECTORY);
        let Ok(providers) = std::fs::read_dir(&root) else {
            return;
        };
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
            // Read once held, so no launch put in force since is missed.
            let recorded = self.record_of(&id).map(|record| match record.installed {
                Installed::Binary { .. } => Some(record.version),
                Installed::Npx { .. } | Installed::Uvx { .. } => None,
            });
            let in_use = self.registry_launch_commands();
            let keep = recorded.as_ref().and_then(Option::as_deref);
            clear_provider_directory(&provider.path(), keep, &in_use);
        }
    }

    /// Sweeps once now, in the background, then each time the provider registry lets a
    /// retired runtime go, until `shutdown`: what an update or uninstall left in use is
    /// removed once nothing runs from it.
    pub fn sweep_as_runtimes_are_let_go(&self, mut shutdown: watch::Receiver<bool>) {
        let mut let_go = self.inner.provider_registry.subscribe_let_go();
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

/// Whether the catalog offers `entry`: never a Native Provider's counterpart, and a
/// compatibility alias only where it is the one installed.
fn installable(entry: &Entry, installs: &Installs) -> bool {
    !entry.counterpart_of_a_native_provider()
        && (!entry.legacy_alias() || installs.providers.contains_key(&entry.id))
}

/// Removes from a Provider's `directory` every staging directory, and every version but
/// `keep` that none of `in_use` runs from, then the directory itself where that leaves it
/// empty. What cannot be removed now is left for a later sweep.
fn clear_provider_directory(directory: &Path, keep: Option<&str>, in_use: &[PathBuf]) {
    let Ok(children) = std::fs::read_dir(directory) else {
        return;
    };
    for child in children.flatten() {
        let name = child.file_name();
        let name = name.to_string_lossy();
        let staging = name.starts_with(STAGING_PREFIX);
        let needed = !staging
            && (keep == Some(&*name)
                || in_use
                    .iter()
                    .any(|command| command.starts_with(child.path())));
        if needed {
            continue;
        }
        if let Err(error) = remove_path(&child.path()) {
            tracing::debug!(path = ?child.path(), "could not sweep an ACP install: {error}");
        }
    }
    // Removed only where empty.
    let _ = std::fs::remove_dir(directory);
}

/// Runs `work` off the async runtime.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> Result<T, InstallRefusal> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(storage)?
        .map_err(storage)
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
