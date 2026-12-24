//! What the updater asks of where releases are published (ADR-0098): which release is latest, by a `HEAD` that
//! GitHub answers with a redirect and counts against no rate limit, and a release's documents and archive, each read
//! no further than it may be.

use std::{path::Path, time::Duration};

use futures_util::StreamExt;
use ring::digest;
use shaman_release_manifest::{FileRef, Sha256, Version};
use tokio::{io::AsyncWriteExt, sync::OnceCell};

use super::access::ReleaseSource;

/// How many redirects a download follows: GitHub sends a release's asset on to where it is stored, once.
const MOST_REDIRECTS: usize = 5;

/// Why something the updater asked of where releases are published failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FetchError {
    /// The network or the disk failed, or the host did: worth trying again later.
    Transient(String),
    /// The host answered with what no release should be: tried again only at the next ordinary check.
    Invalid(String),
    /// A release's manifest or notes failed their verification: tried again only at the next ordinary check.
    Refused(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient(reason) | Self::Invalid(reason) | Self::Refused(reason) => {
                f.write_str(reason)
            }
        }
    }
}

/// The clients releases are asked for with: one following no redirect, which reads the latest release's tag off
/// GitHub's, and one following them to where a release's assets are stored. Plain HTTP is spoken only to releases
/// served on this machine.
pub(crate) struct ReleaseHttp {
    clients: OnceCell<(reqwest::Client, reqwest::Client)>,
    loopback: bool,
    timeout: Duration,
}

impl ReleaseHttp {
    pub(crate) fn new(source: &ReleaseSource, timeout: Duration) -> Self {
        Self {
            clients: OnceCell::new(),
            loopback: source.on_loopback(),
            timeout,
        }
    }

    async fn clients(&self) -> Result<&(reqwest::Client, reqwest::Client), FetchError> {
        let loopback = self.loopback;
        let timeout = self.timeout;
        self.clients
            .get_or_try_init(|| async move {
                // Reading the platform's trust store may block, so the clients are built off the runtime.
                tokio::task::spawn_blocking(move || build_clients(loopback, timeout))
                    .await
                    .map_err(|error| FetchError::Transient(error.to_string()))?
            })
            .await
    }
}

fn build_clients(
    loopback: bool,
    timeout: Duration,
) -> Result<(reqwest::Client, reqwest::Client), FetchError> {
    let builder = || {
        let builder = reqwest::Client::builder()
            .connect_timeout(timeout)
            .user_agent(concat!("shaman/", env!("CARGO_PKG_VERSION")));
        if loopback {
            builder.no_proxy()
        } else {
            builder.https_only(true).use_preconfigured_tls(
                crate::outbound_tls::platform_tls_config("Shaman's releases"),
            )
        }
    };
    let failed = |error: reqwest::Error| FetchError::Transient(error.to_string());
    let discovering = builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(failed)?;
    let redirects = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= MOST_REDIRECTS {
            attempt.error("it redirected too many times")
        } else if !loopback && attempt.url().scheme() != "https" {
            attempt.error("it redirected away from HTTPS")
        } else {
            attempt.follow()
        }
    });
    let fetching = builder().redirect(redirects).build().map_err(failed)?;
    Ok((discovering, fetching))
}

/// The latest release, as against the running one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Latest {
    /// No newer release than the running one.
    NotNewer,
    /// A newer release, by its tag.
    Newer { tag: String, version: Version },
}

/// Which release is latest, read off the redirect `HEAD <base>/releases/latest` answers, asking for nothing more: a
/// tag naming no stable version, such as a pre-release's, is refused, and one no newer than `running` is no update.
pub(crate) async fn latest(
    http: &ReleaseHttp,
    source: &ReleaseSource,
    running: Version,
) -> Result<Latest, FetchError> {
    let (discovering, _) = http.clients().await?;
    let response = discovering
        .head(source.latest_url())
        .send()
        .await
        .map_err(|error| {
            FetchError::Transient(format!("could not ask for the latest release: {error}"))
        })?;
    let status = response.status();
    if status.is_server_error() {
        return Err(FetchError::Transient(format!(
            "the latest release could not be read: {status}"
        )));
    }
    if !status.is_redirection() {
        return Err(FetchError::Invalid(format!(
            "the latest release was answered with {status}, not a redirect to it"
        )));
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .ok_or_else(|| {
            FetchError::Invalid("the latest release's redirect names nowhere".to_owned())
        })?;
    let tag = tag_of(location).ok_or_else(|| {
        FetchError::Invalid(format!(
            "the latest release's redirect names no release: {location}"
        ))
    })?;
    let Some(version) = Version::from_tag(tag) else {
        // A pre-release is on no stable track: there is no update to it, rather than a failure.
        if is_prerelease(tag) {
            return Ok(Latest::NotNewer);
        }
        return Err(FetchError::Invalid(format!(
            "the latest release, {tag}, is no stable release"
        )));
    };
    if version <= running {
        return Ok(Latest::NotNewer);
    }
    Ok(Latest::Newer {
        tag: tag.to_owned(),
        version,
    })
}

/// Whether `tag` names a pre-release or build of a stable version, as `v1.2.3-rc.1` and `v1.2.3+abc` do.
fn is_prerelease(tag: &str) -> bool {
    tag.strip_prefix('v')
        .and_then(|rest| rest.split_once(['-', '+']))
        .is_some_and(|(core, rest)| !rest.is_empty() && core.parse::<Version>().is_ok())
}

/// The tag a redirect to a release's page names: the segment after `/releases/tag/`.
fn tag_of(location: &str) -> Option<&str> {
    let path = location.split(['?', '#']).next()?;
    let (_, tag) = path.rsplit_once("/releases/tag/")?;
    (!tag.is_empty() && !tag.contains('/')).then_some(tag)
}

/// The asset `filename` of the release `tag`, read no further than `cap` bytes.
pub(crate) async fn read_asset(
    http: &ReleaseHttp,
    source: &ReleaseSource,
    tag: &str,
    filename: &str,
    cap: usize,
) -> Result<Vec<u8>, FetchError> {
    let (_, fetching) = http.clients().await?;
    let response = fetching
        .get(source.download_url(tag, filename))
        .timeout(http.timeout)
        .send()
        .await
        .map_err(|error| {
            FetchError::Transient(format!("could not download {filename}: {error}"))
        })?;
    let response = answered(response, filename)?;
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            FetchError::Transient(format!("could not download {filename}: {error}"))
        })?;
        if body.len() + chunk.len() > cap {
            return Err(FetchError::Invalid(format!(
                "{filename} is larger than the {cap} bytes it may be"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Downloads the asset `pinned` names of the release `tag` to `destination`, through a `.tmp` beside it, holding it
/// as it arrives to the size `pinned` gives and, once whole, to its SHA-256. `progress` hears how many bytes have
/// arrived of how many. A download that does not match leaves nothing behind.
pub(crate) async fn download(
    http: &ReleaseHttp,
    source: &ReleaseSource,
    tag: &str,
    pinned: &FileRef,
    destination: &Path,
    idle_timeout: Duration,
    mut progress: impl FnMut(u64, u64),
) -> Result<(), FetchError> {
    let filename = pinned.filename.as_str();
    let partial = destination.with_extension(partial_extension(destination));
    let result = async {
        let (_, fetching) = http.clients().await?;
        let response = fetching
            .get(source.download_url(tag, filename))
            .send()
            .await
            .map_err(|error| {
                FetchError::Transient(format!("could not download {filename}: {error}"))
            })?;
        let response = answered(response, filename)?;
        let disk = |error: std::io::Error| {
            FetchError::Transient(format!("could not save {filename}: {error}"))
        };
        let mut file = tokio::fs::File::create(&partial).await.map_err(disk)?;
        let mut context = digest::Context::new(&digest::SHA256);
        let mut received = 0u64;
        progress(0, pinned.size);
        let mut stream = response.bytes_stream();
        loop {
            let Ok(next) = tokio::time::timeout(idle_timeout, stream.next()).await else {
                return Err(FetchError::Transient(format!(
                    "the download of {filename} stalled: nothing arrived for {idle_timeout:?}"
                )));
            };
            let Some(chunk) = next else {
                break;
            };
            let chunk = chunk.map_err(|error| {
                FetchError::Transient(format!("could not download {filename}: {error}"))
            })?;
            received += chunk.len() as u64;
            if received > pinned.size {
                return Err(FetchError::Invalid(format!(
                    "{filename} is larger than the {} bytes its manifest pins",
                    pinned.size
                )));
            }
            context.update(&chunk);
            file.write_all(&chunk).await.map_err(disk)?;
            progress(received, pinned.size);
        }
        file.flush().await.map_err(disk)?;
        if !shaman_private_files::durability_sync_skipped() {
            file.sync_all().await.map_err(disk)?;
        }
        drop(file);
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(context.finish().as_ref());
        pinned
            .check(Sha256(sha256), received)
            .map_err(|mismatch| FetchError::Invalid(format!("{filename} {mismatch}")))?;
        tokio::fs::rename(&partial, destination).await.map_err(disk)
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&partial).await;
    }
    result
}

/// The extension a partial download of `destination` is kept under: its own, then `.tmp`.
fn partial_extension(destination: &Path) -> String {
    match destination.extension() {
        Some(extension) => format!("{}.tmp", extension.to_string_lossy()),
        None => "tmp".to_owned(),
    }
}

/// `response` where it answered with the asset, or why not: a release missing an asset is not one to try again soon,
/// and a host failing is.
fn answered(response: reqwest::Response, filename: &str) -> Result<reqwest::Response, FetchError> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        Err(FetchError::Transient(format!(
            "could not download {filename}: {status}"
        )))
    } else {
        Err(FetchError::Invalid(format!(
            "could not download {filename}: {status}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_pages_tag_is_its_last_segment() {
        assert_eq!(
            tag_of("https://github.com/jake-tucker/shaman/releases/tag/v0.5.3"),
            Some("v0.5.3")
        );
        assert_eq!(
            tag_of("/jake-tucker/shaman/releases/tag/v1.0.0?x=1"),
            Some("v1.0.0")
        );
        assert_eq!(
            tag_of("https://github.com/jake-tucker/shaman/releases"),
            None
        );
        assert_eq!(
            tag_of("https://github.com/jake-tucker/shaman/releases/tag/"),
            None
        );
        assert_eq!(
            tag_of("https://github.com/jake-tucker/shaman/releases/tag/v1/x"),
            None
        );
    }

    #[test]
    fn a_pre_release_tag_is_told_from_one_naming_nothing() {
        assert!(is_prerelease("v0.6.0-rc.1"));
        assert!(is_prerelease("v0.6.0+build.7"));
        assert!(!is_prerelease("v0.6.0"));
        assert!(!is_prerelease("v0.6.0-"));
        assert!(!is_prerelease("nightly-2026-12-04"));
        assert!(!is_prerelease("v0.6-rc.1"));
    }

    #[test]
    fn a_partial_download_keeps_its_own_extension_first() {
        assert_eq!(partial_extension(Path::new("a/x.tar.gz")), "gz.tmp");
        assert_eq!(partial_extension(Path::new("a/x")), "tmp");
    }
}
