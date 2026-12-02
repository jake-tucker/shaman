//! Reading the ACP Registry, lazily: only when the user browses or refreshes it, or installs or
//! updates from it, and never as the Server starts or on any schedule of its own.
//!
//! What was read is kept in `acp-registry-cache.json` under the data directory and trusted for
//! a while (five minutes, as the ACP Registry's CDN caches it), then asked again
//! conditionally, with the `ETag` it came with. Where the ACP Registry cannot be reached what
//! was read last is offered, marked stale; where nothing has been read yet there is nothing to
//! offer, since no copy of it is built into Shaman. The quarantine list beside the manifest is
//! read on a best-effort basis: any failure reading it leaves nothing quarantined rather than
//! failing the read. Neither is read past a bound on its size.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Manifest, http::RegistryHttp};
use crate::clock::ServerClock;

/// Where the ACP Registry's manifest is published.
pub(crate) const MANIFEST_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// Where the ACP Registry's quarantine list is kept: entries it publishes but no longer
/// vouches for.
pub(crate) const QUARANTINE_URL: &str =
    "https://raw.githubusercontent.com/agentclientprotocol/registry/main/quarantine.json";
/// The file under the data directory what was read of the ACP Registry is kept in.
pub(crate) const CACHE_FILE: &str = "acp-registry-cache.json";
/// How long what was read is trusted before it is asked again: as long as the CDN caches it.
pub(crate) const CACHE_TTL: Duration = Duration::from_secs(300);
/// How long one read of the manifest or the quarantine list may take.
pub(crate) const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// The most bytes the manifest may be: far past the 75 KB it is, short of exhausting memory.
pub(crate) const MOST_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
/// The most bytes the quarantine list may be.
const MOST_QUARANTINE_BYTES: usize = 1024 * 1024;

/// The ACP Registry could not be read, and nothing read of it before is kept to offer instead.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegistryUnreachable {
    /// What went wrong, for the Log.
    pub detail: String,
    /// Whether the failure came from a TLS certificate the machine's trust store refused.
    pub untrusted_certificate: bool,
}

impl std::fmt::Display for RegistryUnreachable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.untrusted_certificate {
            formatter.write_str(
                "the ACP registry's certificate is not one this machine's trust store trusts",
            )
        } else {
            formatter.write_str(
                "the ACP registry could not be reached, and Shaman has not read it before; try \
                 again once this machine is online",
            )
        }
    }
}

/// What was read of the ACP Registry, and how fresh it is.
#[derive(Clone, Debug)]
pub(crate) struct Fetched {
    pub(crate) manifest: Arc<Manifest>,
    /// Each quarantined entry's ID, beside why.
    pub(crate) quarantine: Arc<BTreeMap<String, String>>,
    pub(crate) fetched_at_millis: u64,
    /// Whether the ACP Registry could not be reached, so this is what was read last.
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

/// Where the ACP Registry is read from and the bounds each read keeps.
pub(crate) struct FetchBounds {
    pub(crate) manifest_url: String,
    pub(crate) quarantine_url: String,
    pub(crate) ttl: Duration,
    pub(crate) timeout: Duration,
    pub(crate) most_manifest_bytes: usize,
}

/// Reads the ACP Registry and keeps what it read.
pub(crate) struct RegistryFetcher {
    http: RegistryHttp,
    bounds: FetchBounds,
    clock: ServerClock,
    cache_path: PathBuf,
    /// What was read last, from the network or from the cache file as the fetcher was built.
    cached: Mutex<Option<Cached>>,
    /// Held across a read of the ACP Registry, so readers at once share one, and across the
    /// write of what it read, so writes land in the order they were read.
    reading: tokio::sync::Mutex<()>,
}

impl RegistryFetcher {
    /// A fetcher keeping what it reads under `data_dir`, holding what is kept there already.
    pub(crate) fn new(
        http: RegistryHttp,
        data_dir: &Path,
        bounds: FetchBounds,
        clock: ServerClock,
    ) -> Self {
        let cache_path = data_dir.join(CACHE_FILE);
        let cached = load(&cache_path);
        Self {
            http,
            bounds,
            clock,
            cache_path,
            cached: Mutex::new(cached),
            reading: tokio::sync::Mutex::new(()),
        }
    }

    fn lock_cached(&self) -> std::sync::MutexGuard<'_, Option<Cached>> {
        self.cached
            .lock()
            .expect("ACP Registry cache lock is not poisoned")
    }

    /// What was read of the ACP Registry last, without reading it: nothing where it never was.
    pub(crate) fn cached(&self) -> Option<Fetched> {
        self.lock_cached()
            .as_ref()
            .map(|cached| cached.fetched(false))
    }

    /// The ACP Registry, read again where what was read last is older than the cache is
    /// trusted for, or `refresh` asks for it afresh. Where it cannot be read, what was read
    /// last, marked stale.
    pub(crate) async fn read(&self, refresh: bool) -> Result<Fetched, RegistryUnreachable> {
        let _reading = self.reading.lock().await;
        let now = self.clock.now().0;
        let (etag, fresh) = match self.lock_cached().as_ref() {
            Some(cached) => {
                let age = now.saturating_sub(cached.document.fetched_at_millis);
                let fresh = !refresh && u128::from(age) < self.bounds.ttl.as_millis();
                (
                    cached.document.etag.clone(),
                    fresh.then(|| cached.fetched(false)),
                )
            }
            None => (None, None),
        };
        if let Some(fresh) = fresh {
            return Ok(fresh);
        }
        match self.fetch_manifest(etag.as_deref()).await {
            Ok(read) => {
                let quarantine = self.fetch_quarantine().await;
                let (fetched, document) =
                    self.keep(read, quarantine, now)
                        .ok_or_else(|| RegistryUnreachable {
                            detail: "it said nothing changed of a manifest Shaman no longer keeps"
                                .to_owned(),
                            untrusted_certificate: false,
                        })?;
                let path = self.cache_path.clone();
                match tokio::task::spawn_blocking(move || write_document(&path, &document)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(
                        "could not keep what was read of the ACP Registry: {error:#}"
                    ),
                    Err(error) => {
                        tracing::warn!("could not keep what was read of the ACP Registry: {error}")
                    }
                }
                Ok(fetched)
            }
            Err(failure) => {
                tracing::warn!("could not read the ACP Registry: {}", failure.detail);
                self.lock_cached()
                    .as_ref()
                    .map(|cached| cached.fetched(true))
                    .ok_or(failure)
            }
        }
    }

    /// Holds what was read, answering it and the document to keep on disk: nothing where the
    /// ACP Registry said the manifest is unchanged but none is held to be unchanged from.
    fn keep(
        &self,
        read: ManifestRead,
        quarantine: BTreeMap<String, String>,
        now: u64,
    ) -> Option<(Fetched, CacheDocument)> {
        let mut cached = self.lock_cached();
        let kept = match (read, cached.take()) {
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
        let answer = (kept.fetched(false), kept.document.clone());
        *cached = Some(kept);
        Some(answer)
    }

    async fn fetch_manifest(
        &self,
        etag: Option<&str>,
    ) -> Result<ManifestRead, RegistryUnreachable> {
        let failed = |detail: String| RegistryUnreachable {
            detail,
            untrusted_certificate: false,
        };
        let http = self.http.client().await.map_err(failed)?;
        let read = async {
            let mut request = http.get(&self.bounds.manifest_url);
            if let Some(etag) = etag {
                request = request.header(header::IF_NONE_MATCH, etag);
            }
            let response = request.send().await.map_err(|error| RegistryUnreachable {
                untrusted_certificate: crate::outbound_tls::untrusted_certificate(&error),
                detail: error.to_string(),
            })?;
            if response.status() == StatusCode::NOT_MODIFIED && etag.is_some() {
                return Ok(ManifestRead::Unchanged);
            }
            let response = response
                .error_for_status()
                .map_err(|error| failed(error.to_string()))?;
            let etag = response
                .headers()
                .get(header::ETAG)
                .and_then(|etag| etag.to_str().ok())
                .map(str::to_owned);
            let body = read_bounded(response, self.bounds.most_manifest_bytes)
                .await
                .map_err(failed)?;
            let value = serde_json::from_slice::<Value>(&body)
                .map_err(|error| failed(error.to_string()))?;
            let manifest = Manifest::read(&value)
                .ok_or_else(|| failed("it answered no manifest".to_owned()))?;
            Ok(ManifestRead::Changed {
                etag,
                value,
                manifest,
            })
        };
        tokio::time::timeout(self.bounds.timeout, read)
            .await
            .unwrap_or_else(|_| Err(failed("it did not answer in time".to_owned())))
    }

    /// The quarantine list, or nothing quarantined where it cannot be read.
    async fn fetch_quarantine(&self) -> BTreeMap<String, String> {
        let read = async {
            let http = self.http.client().await?;
            let response = http
                .get(&self.bounds.quarantine_url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|error| error.to_string())?;
            let body = read_bounded(response, MOST_QUARANTINE_BYTES).await?;
            serde_json::from_slice::<BTreeMap<String, String>>(&body)
                .map_err(|error| error.to_string())
        };
        match tokio::time::timeout(self.bounds.timeout, read).await {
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

/// `response`'s body, refused where it runs past `most` bytes.
async fn read_bounded(mut response: reqwest::Response, most: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| error.to_string())? {
        if body.len() + chunk.len() > most {
            return Err(format!("it answered more than {most} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// What the cache file at `path` holds, where it holds anything readable.
fn load(path: &Path) -> Option<Cached> {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(?path, "could not read the ACP Registry cache: {error}");
            return None;
        }
    };
    let document = serde_json::from_slice::<CacheDocument>(&text)
        .inspect_err(|error| {
            tracing::warn!(?path, "the ACP Registry cache is unreadable: {error}");
        })
        .ok()?;
    Cached::from_document(document)
}

fn write_document(path: &Path, document: &CacheDocument) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(document)?;
    crate::runtime::replace_private_file(path, &bytes)
}
