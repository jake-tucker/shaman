//! Reading the ACP Registry, lazily: only when the user browses or refreshes it, or installs or
//! updates from it, and never as the Server starts or on any schedule of its own.
//!
//! What was read is kept in `acp-registry-cache.json` under the data directory and trusted for
//! a while (five minutes, as the Registry's CDN caches it), then asked again conditionally,
//! with the `ETag` it came with. Where the Registry cannot be reached what was read last is
//! offered, marked stale; where nothing has been read yet there is nothing to offer, since no
//! copy of the Registry is built into Shaman. The quarantine list beside the manifest is read
//! on a best-effort basis: any failure reading it leaves nothing quarantined rather than
//! failing the read.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Manifest, http::RegistryHttp};

/// Where the Registry's manifest is published.
pub(crate) const MANIFEST_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// Where the Registry's quarantine list is kept: entries it publishes but no longer vouches for.
pub(crate) const QUARANTINE_URL: &str =
    "https://raw.githubusercontent.com/agentclientprotocol/registry/main/quarantine.json";
/// The file under the data directory what was read of the Registry is kept in.
pub(crate) const CACHE_FILE: &str = "acp-registry-cache.json";
/// How long what was read is trusted before it is asked again: as long as the CDN caches it.
pub(crate) const CACHE_TTL: Duration = Duration::from_secs(300);
/// How long one read of the manifest or the quarantine list may take.
pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(30);

/// The Registry could not be read, and nothing read of it before is kept to offer instead.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegistryUnreachable {
    /// What went wrong, for the Log.
    pub detail: String,
}

impl std::fmt::Display for RegistryUnreachable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "the ACP registry could not be reached, and Shaman has not read it before; try again \
             once this machine is online",
        )
    }
}

/// What was read of the Registry, and how fresh it is.
#[derive(Clone, Debug)]
pub(crate) struct Fetched {
    pub(crate) manifest: Arc<Manifest>,
    /// Each quarantined entry's ID, beside why.
    pub(crate) quarantine: Arc<BTreeMap<String, String>>,
    pub(crate) fetched_at_millis: u64,
    /// Whether the Registry could not be reached, so this is what was read last.
    pub(crate) stale: bool,
}

/// What `acp-registry-cache.json` holds.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct CacheDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    fetched_at_millis: u64,
    /// The manifest as it was read, kept whole so a field a later Shaman reads is not lost.
    manifest: Value,
    #[serde(default)]
    quarantine: BTreeMap<String, String>,
}

/// What is held of the cache in memory: the document, and the manifest read from it.
struct Cached {
    document: CacheDocument,
    manifest: Arc<Manifest>,
    quarantine: Arc<BTreeMap<String, String>>,
}

impl Cached {
    fn from_document(document: CacheDocument) -> Option<Self> {
        let manifest = Arc::new(Manifest::read(&document.manifest)?);
        let quarantine = Arc::new(document.quarantine.clone());
        Some(Self {
            document,
            manifest,
            quarantine,
        })
    }

    fn fetched(&self, stale: bool) -> Fetched {
        Fetched {
            manifest: self.manifest.clone(),
            quarantine: self.quarantine.clone(),
            fetched_at_millis: self.document.fetched_at_millis,
            stale,
        }
    }
}

/// Reads the Registry and keeps what it read.
pub(crate) struct RegistryFetcher {
    http: RegistryHttp,
    manifest_url: String,
    quarantine_url: String,
    cache_path: PathBuf,
    ttl: Duration,
    timeout: Duration,
    /// What is held of the cache, read from disk the first time it is wanted.
    cached: Mutex<Option<Option<Cached>>>,
    /// Held across a read of the Registry, so readers at once share one.
    reading: tokio::sync::Mutex<()>,
}

impl RegistryFetcher {
    pub(crate) fn new(http: RegistryHttp, data_dir: &Path) -> Self {
        Self {
            http,
            manifest_url: MANIFEST_URL.to_owned(),
            quarantine_url: QUARANTINE_URL.to_owned(),
            cache_path: data_dir.join(CACHE_FILE),
            ttl: CACHE_TTL,
            timeout: FETCH_TIMEOUT,
            cached: Mutex::new(None),
            reading: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn with_urls(mut self, manifest: String, quarantine: String) -> Self {
        self.manifest_url = manifest;
        self.quarantine_url = quarantine;
        self
    }

    pub(crate) fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// What was read of the Registry last, without reading it: nothing where it never was.
    pub(crate) fn cached(&self) -> Option<Fetched> {
        self.with_cached(|cached| cached.map(|cached| cached.fetched(false)))
    }

    /// The Registry, read again where what was read last is older than the cache is trusted
    /// for, or `refresh` asks for it afresh. Where it cannot be read, what was read last,
    /// marked stale.
    pub(crate) async fn read(&self, refresh: bool) -> Result<Fetched, RegistryUnreachable> {
        let _reading = self.reading.lock().await;
        let now = now_millis();
        let (etag, fresh) = self.with_cached(|cached| match cached {
            Some(cached) => {
                let age = now.saturating_sub(cached.document.fetched_at_millis);
                let fresh = !refresh && u128::from(age) < self.ttl.as_millis();
                (
                    cached.document.etag.clone(),
                    fresh.then(|| cached.fetched(false)),
                )
            }
            None => (None, None),
        });
        if let Some(fresh) = fresh {
            return Ok(fresh);
        }
        match self.fetch_manifest(etag.as_deref()).await {
            Ok(read) => {
                let quarantine = self.fetch_quarantine().await;
                self.keep(read, quarantine, now)
                    .ok_or_else(|| RegistryUnreachable {
                        detail: "it said nothing changed of a manifest Shaman no longer keeps"
                            .to_owned(),
                    })
            }
            Err(detail) => {
                tracing::warn!("could not read the ACP Registry: {detail}");
                self.with_cached(|cached| cached.map(|cached| cached.fetched(true)))
                    .ok_or(RegistryUnreachable { detail })
            }
        }
    }

    fn with_cached<T>(&self, read: impl FnOnce(Option<&Cached>) -> T) -> T {
        let mut cached = self
            .cached
            .lock()
            .expect("Registry cache lock is not poisoned");
        let cached = cached.get_or_insert_with(|| self.load());
        read(cached.as_ref())
    }

    /// What `acp-registry-cache.json` holds, where it holds anything readable.
    fn load(&self) -> Option<Cached> {
        let text = match std::fs::read(&self.cache_path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!(path = ?self.cache_path, "could not read the ACP Registry cache: {error}");
                return None;
            }
        };
        let document = serde_json::from_slice::<CacheDocument>(&text)
            .inspect_err(|error| {
                tracing::warn!(path = ?self.cache_path, "the ACP Registry cache is unreadable: {error}");
            })
            .ok()?;
        Cached::from_document(document)
    }

    /// Keeps what was read, in memory and on disk, answering it: nothing where the Registry
    /// said the manifest is unchanged but none is kept to be unchanged from.
    fn keep(
        &self,
        read: ManifestRead,
        quarantine: BTreeMap<String, String>,
        now: u64,
    ) -> Option<Fetched> {
        let mut cached = self
            .cached
            .lock()
            .expect("Registry cache lock is not poisoned");
        let previous = cached.take().flatten();
        let kept = match (read, previous) {
            (ManifestRead::Unchanged, Some(previous)) => Cached {
                document: CacheDocument {
                    fetched_at_millis: now,
                    quarantine: quarantine.clone(),
                    ..previous.document
                },
                manifest: previous.manifest,
                quarantine: Arc::new(quarantine),
            },
            (
                ManifestRead::Changed {
                    etag,
                    value,
                    manifest,
                },
                _,
            ) => Cached {
                document: CacheDocument {
                    etag,
                    fetched_at_millis: now,
                    manifest: value,
                    quarantine: quarantine.clone(),
                },
                manifest: Arc::new(manifest),
                quarantine: Arc::new(quarantine),
            },
            (ManifestRead::Unchanged, None) => return None,
        };
        match serde_json::to_vec(&kept.document) {
            Ok(bytes) => {
                if let Err(error) = crate::runtime::replace_private_file(&self.cache_path, &bytes) {
                    tracing::warn!("could not keep what was read of the ACP Registry: {error:#}");
                }
            }
            Err(error) => tracing::warn!("could not write the ACP Registry cache: {error}"),
        }
        let fetched = kept.fetched(false);
        *cached = Some(Some(kept));
        Some(fetched)
    }

    async fn fetch_manifest(&self, etag: Option<&str>) -> Result<ManifestRead, String> {
        let http = self
            .http
            .client()
            .await
            .map_err(|error| error.to_string())?;
        let read = async {
            let mut request = http.get(&self.manifest_url);
            if let Some(etag) = etag {
                request = request.header(header::IF_NONE_MATCH, etag);
            }
            let response = request.send().await.map_err(|error| error.to_string())?;
            if response.status() == StatusCode::NOT_MODIFIED && etag.is_some() {
                return Ok(ManifestRead::Unchanged);
            }
            let response = response
                .error_for_status()
                .map_err(|error| error.to_string())?;
            let etag = response
                .headers()
                .get(header::ETAG)
                .and_then(|etag| etag.to_str().ok())
                .map(str::to_owned);
            let value = response
                .json::<Value>()
                .await
                .map_err(|error| error.to_string())?;
            let manifest =
                Manifest::read(&value).ok_or_else(|| "it answered no manifest".to_owned())?;
            Ok(ManifestRead::Changed {
                etag,
                value,
                manifest,
            })
        };
        tokio::time::timeout(self.timeout, read)
            .await
            .unwrap_or_else(|_| Err("it did not answer in time".to_owned()))
    }

    /// The quarantine list, or nothing quarantined where it cannot be read.
    async fn fetch_quarantine(&self) -> BTreeMap<String, String> {
        let read = async {
            let http = self
                .http
                .client()
                .await
                .map_err(|error| error.to_string())?;
            http.get(&self.quarantine_url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| error.to_string())?
                .json::<BTreeMap<String, String>>()
                .await
                .map_err(|error| error.to_string())
        };
        match tokio::time::timeout(self.timeout, read).await {
            Ok(Ok(quarantine)) => quarantine,
            Ok(Err(detail)) => {
                tracing::debug!("could not read the ACP Registry's quarantine list: {detail}");
                BTreeMap::new()
            }
            Err(_) => {
                tracing::debug!("the ACP Registry's quarantine list did not answer in time");
                BTreeMap::new()
            }
        }
    }
}

/// What a read of the manifest found.
enum ManifestRead {
    /// It is what was read last, as its `ETag` says.
    Unchanged,
    Changed {
        etag: Option<String>,
        value: Value,
        manifest: Manifest,
    },
}

pub(crate) fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}
