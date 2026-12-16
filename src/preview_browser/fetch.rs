//! Streaming download and integrity verification for the managed preview browser.
//!
//! Downloads go over HTTPS using the operating system's trust store (sharing
//! `crate::outbound_tls` with Shaman's ACP Registry and other outbound clients);
//! plain HTTP is admitted only for loopback test fixtures. Downloads stream to a
//! temporary file, enforce the pinned byte length while reading, compute SHA-256
//! incrementally, and delete the temporary file on any failure.

use std::{fmt, path::Path, sync::Arc, time::Duration};

use futures_util::StreamExt as _;
use reqwest::Url;
use ring::digest;
use tokio::{io::AsyncWriteExt as _, sync::OnceCell};

use super::manifest::PinnedArchive;

/// Maximum number of HTTP redirects followed while fetching a browser archive.
const MOST_REDIRECTS: usize = 5;

/// Default connect timeout for downloading the preview browser.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// Default idle timeout while streaming chunks from the download response.
pub const DEFAULT_DOWNLOAD_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Progress milestones emitted while preparing the managed preview browser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallProgress {
    /// Installation is starting (waiting for cross-process lock or initial
    /// download response headers).
    Preparing,
    Downloading {
        received_bytes: u64,
        total_bytes: u64,
    },
    Verifying,
    Extracting,
    Complete,
}

impl InstallProgress {
    /// Concise, user-facing progress label suitable for live `preview_visual`
    /// transcript rows and MCP progress messages.
    pub fn display_label(&self) -> String {
        match *self {
            Self::Preparing => "preparing preview browser".to_owned(),
            Self::Downloading {
                received_bytes,
                total_bytes,
            } => {
                if total_bytes > 0 {
                    let clamped = received_bytes.min(total_bytes);
                    let pct = ((clamped.saturating_mul(100)) / total_bytes).min(100);
                    format!(
                        "downloading preview browser · {} ({pct}%)",
                        format_transfer_progress(clamped, total_bytes)
                    )
                } else {
                    "downloading preview browser".to_owned()
                }
            }
            Self::Verifying => "verifying preview browser".to_owned(),
            Self::Extracting => "extracting preview browser".to_owned(),
            Self::Complete => "preview browser ready".to_owned(),
        }
    }

    /// Whether this update represents a phase transition or terminal milestone
    /// that callers should always emit without byte-level throttling.
    pub fn is_phase_milestone(&self) -> bool {
        match *self {
            Self::Downloading {
                received_bytes,
                total_bytes,
            } => received_bytes == 0 || (total_bytes > 0 && received_bytes >= total_bytes),
            Self::Preparing | Self::Verifying | Self::Extracting | Self::Complete => true,
        }
    }
}

fn format_transfer_progress(received_bytes: u64, total_bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const KIB: u64 = 1024;
    if total_bytes >= MIB {
        format!(
            "{:.1} / {:.1} MiB",
            received_bytes as f64 / MIB as f64,
            total_bytes as f64 / MIB as f64
        )
    } else if total_bytes >= KIB {
        format!(
            "{:.1} / {:.1} KiB",
            received_bytes as f64 / KIB as f64,
            total_bytes as f64 / KIB as f64
        )
    } else {
        format!("{received_bytes} / {total_bytes} B")
    }
}

/// Errors produced while downloading and verifying a pinned archive.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DownloadError {
    DisallowedUrl(String),
    Network(String),
    HttpStatus { status: u16, url: String },
    Stalled(Duration),
    LengthMismatch { expected: u64, actual: u64 },
    ChecksumMismatch { expected: String, actual: String },
    Io(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisallowedUrl(reason) => write!(f, "refused download URL: {reason}"),
            Self::Network(reason) => write!(f, "could not download preview browser: {reason}"),
            Self::HttpStatus { status, url } => {
                write!(
                    f,
                    "preview browser download from {url} returned HTTP {status}"
                )
            }
            Self::Stalled(timeout) => write!(
                f,
                "preview browser download stalled: no data arrived for {timeout:?}"
            ),
            Self::LengthMismatch { expected, actual } => write!(
                f,
                "preview browser download length mismatch: expected {expected} bytes, got {actual} bytes"
            ),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "preview browser download SHA-256 mismatch: expected {expected}, got {actual}"
            ),
            Self::Io(reason) => write!(f, "could not save preview browser download: {reason}"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Lazily-constructed HTTP client for preview browser downloads.
#[derive(Clone)]
pub struct PreviewBrowserHttp {
    inner: Arc<HttpInner>,
}

struct HttpInner {
    loopback_fixtures: bool,
    client: OnceCell<reqwest::Client>,
}

impl PreviewBrowserHttp {
    /// Production HTTP client: HTTPS only, honoring the OS trust store and system proxy.
    pub fn new() -> Self {
        Self::built(false)
    }

    /// Test HTTP client: also admits plain HTTP to loopback addresses and skips system proxies.
    pub fn for_loopback_fixtures() -> Self {
        Self::built(true)
    }

    fn built(loopback_fixtures: bool) -> Self {
        Self {
            inner: Arc::new(HttpInner {
                loopback_fixtures,
                client: OnceCell::new(),
            }),
        }
    }

    /// Whether `url` is allowed to be fetched by this client.
    pub fn admits(&self, url: &Url) -> bool {
        crate::outbound_tls::admits_outbound_url(url, self.inner.loopback_fixtures)
    }

    async fn client(&self) -> Result<&reqwest::Client, DownloadError> {
        let loopback_fixtures = self.inner.loopback_fixtures;
        self.inner
            .client
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || {
                    crate::outbound_tls::build_outbound_http_client(
                        "the managed preview browser",
                        loopback_fixtures,
                        MOST_REDIRECTS,
                        Some(DEFAULT_CONNECT_TIMEOUT),
                        Some(concat!("shaman/", env!("CARGO_PKG_VERSION"))),
                    )
                    .map_err(DownloadError::Network)
                })
                .await
                .map_err(|error| DownloadError::Network(error.to_string()))?
            })
            .await
    }
}

impl Default for PreviewBrowserHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PreviewBrowserHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewBrowserHttp")
            .field("loopback_fixtures", &self.inner.loopback_fixtures)
            .finish()
    }
}

/// Downloads `pinned` to `destination` via a `.tmp` sibling file, verifying
/// exact byte length and SHA-256 before moving into place. Removes the `.tmp`
/// file on any error.
pub(crate) async fn download_verified(
    http: &PreviewBrowserHttp,
    pinned: &PinnedArchive,
    destination: &Path,
    idle_timeout: Duration,
    mut on_progress: impl FnMut(InstallProgress),
) -> Result<(), DownloadError> {
    let url = Url::parse(&pinned.url)
        .map_err(|error| DownloadError::DisallowedUrl(format!("invalid URL: {error}")))?;
    if !http.admits(&url) {
        return Err(DownloadError::DisallowedUrl(format!(
            "URL `{url}` must use HTTPS"
        )));
    }

    let partial = partial_path(destination);
    let result = async {
        let client = http.client().await?;
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|error| DownloadError::Network(error.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            return Err(DownloadError::HttpStatus {
                status: status.as_u16(),
                url: pinned.url.clone(),
            });
        }

        let disk = |error: std::io::Error| DownloadError::Io(error.to_string());
        let mut file = tokio::fs::File::create(&partial).await.map_err(disk)?;
        let mut sha256 = digest::Context::new(&digest::SHA256);
        let mut received = 0u64;
        on_progress(InstallProgress::Downloading {
            received_bytes: 0,
            total_bytes: pinned.length,
        });

        let mut stream = response.bytes_stream();
        loop {
            let Ok(next) = tokio::time::timeout(idle_timeout, stream.next()).await else {
                return Err(DownloadError::Stalled(idle_timeout));
            };
            let Some(chunk) = next else {
                break;
            };
            let chunk = chunk.map_err(|error| DownloadError::Network(error.to_string()))?;
            received = received.saturating_add(chunk.len() as u64);
            if received > pinned.length {
                return Err(DownloadError::LengthMismatch {
                    expected: pinned.length,
                    actual: received,
                });
            }
            sha256.update(&chunk);
            file.write_all(&chunk).await.map_err(disk)?;
            on_progress(InstallProgress::Downloading {
                received_bytes: received,
                total_bytes: pinned.length,
            });
        }

        file.flush().await.map_err(disk)?;
        file.sync_all().await.map_err(disk)?;
        drop(file);

        on_progress(InstallProgress::Verifying);

        if received != pinned.length {
            return Err(DownloadError::LengthMismatch {
                expected: pinned.length,
                actual: received,
            });
        }

        let actual_sha256 = hex_lowercase(sha256.finish().as_ref());
        if actual_sha256 != pinned.sha256 {
            return Err(DownloadError::ChecksumMismatch {
                expected: pinned.sha256.clone(),
                actual: actual_sha256,
            });
        }

        tokio::fs::rename(&partial, destination).await.map_err(disk)
    }
    .await;

    if result.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    result
}

/// Computes the lowercase hexadecimal SHA-256 digest of a file on disk.
pub(crate) fn sha256_file(path: &Path) -> std::io::Result<(u64, String)> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut context = digest::Context::new(&digest::SHA256);
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        context.update(&buffer[..read]);
    }
    Ok((total, hex_lowercase(context.finish().as_ref())))
}

/// Computes the lowercase hexadecimal SHA-256 digest of in-memory bytes.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    hex_lowercase(digest::digest(&digest::SHA256, bytes).as_ref())
}

pub(crate) fn hex_lowercase(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn partial_path(destination: &Path) -> std::path::PathBuf {
    let mut os = destination.as_os_str().to_os_string();
    os.push(".tmp");
    std::path::PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_http_client_admits_only_https() {
        let prod = PreviewBrowserHttp::new();
        assert!(prod.admits(&Url::parse("https://storage.googleapis.com/a.zip").unwrap()));
        assert!(!prod.admits(&Url::parse("http://storage.googleapis.com/a.zip").unwrap()));
        assert!(!prod.admits(&Url::parse("http://127.0.0.1:8080/a.zip").unwrap()));
        assert!(!prod.admits(&Url::parse("file:///tmp/a.zip").unwrap()));

        let loopback = PreviewBrowserHttp::for_loopback_fixtures();
        assert!(loopback.admits(&Url::parse("http://127.0.0.1:8080/a.zip").unwrap()));
        assert!(loopback.admits(&Url::parse("http://localhost:8080/a.zip").unwrap()));
        assert!(!loopback.admits(&Url::parse("http://example.com/a.zip").unwrap()));
    }
}
