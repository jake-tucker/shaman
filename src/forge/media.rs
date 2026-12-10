//! The Forge media proxy behind `GET /v1/forge/media` (ADR-0109): an image
//! an issue or pull request shows, fetched with the Server's own credentials
//! — apart from Transcript Pictures (ADR-0086), and kept nowhere.
//!
//! Only HTTPS URLs of GitHub's media hosts, and of the Forge Hosts the
//! Server's Settings name — and of the few subdomains a GitHub Enterprise
//! Server isolates its media on — are fetched, with no user in them, each on
//! the port its host is reached at. GitHub's object storage on S3 is reached
//! only as a redirect from GitHub itself, never asked for directly. A
//! redirect is followed by hand, at most three times, each to a URL as
//! admissible, and the credential is dropped for good once one leaves the
//! hosts it is meant for. What comes back is passed on only where its own
//! bytes say it is a PNG, JPEG, GIF or WebP image of at most [`MEDIA_BYTES`].
//! A Git LFS pointer is followed to the object it points at, and the sign-in
//! page an organisation behind SAML single sign-on answers with is gone
//! round by the signed URL GitHub renders for the image.

use std::{sync::Mutex, time::Duration};

use bytes::Bytes;
use reqwest::Url;

use super::{
    ApiRequest, Forge, ForgeCredential, ForgeError, ForgeHost, Priority, TokenScope,
    held::{Expiring, after, lock},
    transport::{Unread, mebibytes, read_capped, refusal_of, unavailable},
};
use crate::protocol::{ForgeErrorKind, ForgeMediaQuery};

/// The most of an image the proxy passes on.
pub const MEDIA_BYTES: usize = crate::protocol::FORGE_MEDIA_BYTES;
/// The most redirects one image is followed through.
const MOST_REDIRECTS: usize = 3;
/// How many signed URLs are kept.
const SIGNED_URLS_KEPT: usize = 64;

/// The subdomains a GitHub Enterprise Server with subdomain isolation
/// serves an issue's images, a repository's files and avatars from, which
/// its own credential is sent to. No other of its subdomains — uploads,
/// pages, gists, renderings — is fetched at all.
const ENTERPRISE_MEDIA_SUBDOMAINS: [&str; 3] = ["media", "raw", "avatars"];

/// GitHub's hosts a GitHub credential is sent to for an image.
const CREDENTIALED: [&str; 4] = [
    "github.com",
    "www.github.com",
    "raw.githubusercontent.com",
    "media.githubusercontent.com",
];

/// An image the proxy passes on.
#[derive(Clone, Debug)]
pub struct MediaAnswer {
    /// What its bytes say it is.
    pub content_type: &'static str,
    pub body: Bytes,
    /// Whether its URL names it for good — an upload, or a file at a commit
    /// — so a reader may keep it as long as it likes.
    pub immutable: bool,
}

/// Why an image was not passed on.
#[derive(Clone, Debug)]
pub enum MediaFailure {
    /// The URL is none the proxy fetches, or a redirect led somewhere it
    /// does not go: nothing more was asked.
    Refused(String),
    /// What came back is not a PNG, JPEG, GIF or WebP image.
    NotAnImage,
    /// What came back is larger than [`MEDIA_BYTES`].
    TooLarge,
    /// The Forge Host could not give it.
    Forge(ForgeError),
}

impl MediaFailure {
    /// The failure in a sentence, naming no token and no signed URL.
    pub fn message(&self) -> String {
        match self {
            Self::Refused(why) => why.clone(),
            Self::NotAnImage => {
                "what the host answered is not a PNG, JPEG, GIF or WebP image".to_owned()
            }
            Self::TooLarge => format!("the image is larger than {} MiB", mebibytes(MEDIA_BYTES)),
            Self::Forge(error) => error.message.clone(),
        }
    }
}

impl From<ForgeError> for MediaFailure {
    fn from(error: ForgeError) -> Self {
        Self::Forge(error)
    }
}

/// The signed URLs GitHub rendered for images behind single sign-on, per
/// `(token, repository, URL)`, each kept a little less than the five minutes
/// it is good for.
pub(crate) struct SignedUrls {
    kept: Mutex<Expiring<SignedKey, String>>,
    ttl: Duration,
}

/// Which signed URL: the token it was rendered for, the repository it was
/// rendered in, and the image's own URL.
type SignedKey = (TokenScope, String, String);

impl SignedUrls {
    pub(crate) fn new(ttl: Duration) -> Self {
        Self {
            kept: Mutex::new(Expiring::new(SIGNED_URLS_KEPT)),
            ttl,
        }
    }
}

/// Where in a chain of redirects a URL is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// As asked.
    Asked,
    /// By a redirect from one of GitHub's own credentialed hosts.
    FromGithub,
    /// By a redirect from anywhere else.
    Elsewhere,
}

/// Where an image URL may be fetched from, and with which host's credential.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Reach {
    /// With the credential of the Forge Host named.
    Credentialed(ForgeHost),
    /// With no credential.
    Bare,
}

/// What the proxy knows of an image's URL as it was asked.
struct Asked {
    url: Url,
    reach: Reach,
    immutable: bool,
    /// Whether an organisation's single sign-on may stand in its way, so
    /// GitHub's signed URL for it may be asked: an upload to `github.com`.
    attachment: bool,
    /// The repository an upload's own URL names, which no query may change.
    own_repo: Option<String>,
}

impl Forge {
    /// The image `query` names, fetched as the module says.
    pub async fn media(&self, query: &ForgeMediaQuery) -> Result<MediaAnswer, MediaFailure> {
        let asked = self.admit_asked(&query.url)?;
        let credential = match &asked.reach {
            Reach::Credentialed(host) => match self.credential(host, None).await {
                Ok(credential) => Some(credential),
                // A public image needs none.
                Err(error) if error.kind == ForgeErrorKind::NotConfigured => None,
                Err(error) => return Err(error.into()),
            },
            Reach::Bare => None,
        };
        let fetched = self.fetch(asked.url.clone(), credential.clone()).await?;
        let fetched = match fetched {
            Fetched::Html if asked.attachment => {
                let repo = asked.own_repo.clone().or_else(|| query.repo.clone());
                match (credential, repo) {
                    (Some(credential), Some(repo)) => {
                        self.through_single_sign_on(&asked.url, &credential, &repo)
                            .await?
                    }
                    _ => Fetched::Html,
                }
            }
            Fetched::Text(text) if asked.url.host_str() == Some("raw.githubusercontent.com") => {
                if is_lfs_pointer(&text) {
                    let mut object =
                        Url::parse("https://media.githubusercontent.com/").expect("a URL");
                    object.set_path(&format!("/media{}", asked.url.path()));
                    object.set_query(asked.url.query());
                    let credential = self.credential(&ForgeHost::github(), None).await.ok();
                    self.fetch(object, credential).await?
                } else {
                    Fetched::Text(text)
                }
            }
            other => other,
        };
        match fetched {
            Fetched::Image(body) => match sniffed(&body) {
                Some(content_type) => Ok(MediaAnswer {
                    content_type,
                    body,
                    immutable: asked.immutable,
                }),
                None => Err(not_an_image()),
            },
            Fetched::Html | Fetched::Text(_) => Err(not_an_image()),
        }
    }

    /// What the proxy makes of `url` as it is asked, where it fetches it at
    /// all: GitHub's own uploads and files, rewritten to where their bytes
    /// are served, and anything on the Forge Hosts Settings name.
    fn admit_asked(&self, url: &str) -> Result<Asked, MediaFailure> {
        let url = admissible(url)?;
        let host = authority(&url);
        let segments = url
            .path_segments()
            .map(|segments| {
                segments
                    .filter(|segment| !segment.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if host == "github.com" || host == "www.github.com" {
            return match segments.as_slice() {
                ["user-attachments", "assets", _id] => Ok(Asked {
                    url,
                    reach: Reach::Credentialed(ForgeHost::github()),
                    immutable: true,
                    attachment: true,
                    own_repo: None,
                }),
                [owner, repo, "assets", _number, _id] => Ok(Asked {
                    own_repo: Some(format!("{owner}/{repo}")),
                    url,
                    reach: Reach::Credentialed(ForgeHost::github()),
                    immutable: true,
                    attachment: true,
                }),
                [owner, repo, "raw" | "blob", reference, rest @ ..] if !rest.is_empty() => {
                    let mut raw = Url::parse("https://raw.githubusercontent.com/").expect("a URL");
                    raw.set_path(&format!("/{owner}/{repo}/{reference}/{}", rest.join("/")));
                    Ok(Asked {
                        url: raw,
                        reach: Reach::Credentialed(ForgeHost::github()),
                        immutable: is_commit(reference),
                        attachment: false,
                        own_repo: None,
                    })
                }
                _ => Err(refused("it is no image GitHub serves")),
            };
        }
        let reach = self
            .reach_of(&host, Reached::Asked)
            .ok_or_else(|| refused("its host is none this server fetches images from"))?;
        let immutable = host == "raw.githubusercontent.com"
            && segments
                .get(2)
                .is_some_and(|reference| is_commit(reference));
        Ok(Asked {
            url,
            reach,
            immutable,
            attachment: false,
            own_repo: None,
        })
    }

    /// How an image at `authority` — `host[:port]`, as its URL names it —
    /// is fetched, reached as `reached` says, where it is fetched at all.
    fn reach_of(&self, authority: &str, reached: Reached) -> Option<Reach> {
        if CREDENTIALED.contains(&authority) {
            return Some(Reach::Credentialed(ForgeHost::github()));
        }
        if authority.ends_with(".githubusercontent.com") {
            return Some(Reach::Bare);
        }
        // Anyone may name an S3 bucket so: one is GitHub's only where GitHub
        // itself sent the request there.
        if reached == Reached::FromGithub
            && authority.starts_with("github-production-")
            && authority.ends_with(".s3.amazonaws.com")
        {
            return Some(Reach::Bare);
        }
        let settings = self.settings();
        settings
            .hosts
            .keys()
            .filter_map(|configured| ForgeHost::parse(configured))
            .filter(|configured| configured.as_str() != super::host::GITHUB_DOT_COM)
            .find(|configured| enterprise_media_of(configured, authority))
            .map(Reach::Credentialed)
    }

    /// Fetches `url`, following its redirects by hand, with `credential`
    /// until one leaves the hosts it is meant for.
    async fn fetch(
        &self,
        mut url: Url,
        mut credential: Option<ForgeCredential>,
    ) -> Result<Fetched, MediaFailure> {
        let client = self.client().await?;
        let timeout = self.inner.access.timings.request_timeout;
        let mut reached = Reached::Asked;
        for hop in 0..=MOST_REDIRECTS {
            let reach = self
                .reach_of(&authority(&url), reached)
                .ok_or_else(|| refused("it led to a host this server fetches no images from"))?;
            reached = if reach == Reach::Credentialed(ForgeHost::github()) {
                Reached::FromGithub
            } else {
                Reached::Elsewhere
            };
            if let Some(held) = &credential
                && reach != Reach::Credentialed(held.host().clone())
            {
                credential = None;
            }
            let mut request = client
                .get(self.physical(url.as_str())?)
                .header("accept-encoding", "identity")
                .header("user-agent", "shaman");
            if let Some(credential) = &credential {
                request = request.bearer_auth(credential.token());
            }
            let response = tokio::time::timeout(timeout, request.send())
                .await
                .map_err(|_| timed_out())?
                .map_err(|error| unavailable(&error))?;
            let status = response.status().as_u16();
            if (300..400).contains(&status) && status != 304 {
                if hop == MOST_REDIRECTS {
                    return Err(refused("it redirected more than three times"));
                }
                let location = response
                    .headers()
                    .get("location")
                    .and_then(|location| location.to_str().ok())
                    .ok_or_else(|| refused("it redirected nowhere"))?;
                let next = url
                    .join(location)
                    .map_err(|_| refused("it redirected to a URL that could not be read"))?;
                url = admissible(next.as_str())?;
                continue;
            }
            if !(200..300).contains(&status) {
                let refusal = refusal_of(status, "the image's host").unwrap_or_else(|| {
                    ForgeError::new(
                        ForgeErrorKind::UpstreamUnavailable,
                        format!("the image's host answered with status {status}"),
                    )
                });
                if refusal.kind == ForgeErrorKind::Unauthenticated
                    && let Some(credential) = &credential
                {
                    self.refused(credential);
                }
                return Err(refusal.into());
            }
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let body = tokio::time::timeout(timeout, read_capped(response, MEDIA_BYTES))
                .await
                .map_err(|_| timed_out())?
                .map_err(|unread| match unread {
                    Unread::TooLarge => MediaFailure::TooLarge,
                    Unread::Failed(error) => MediaFailure::Forge(error),
                })?;
            return Ok(if content_type.starts_with("text/html") {
                Fetched::Html
            } else if content_type.starts_with("text/plain") {
                Fetched::Text(body)
            } else {
                Fetched::Image(body)
            });
        }
        Err(refused("it redirected more than three times"))
    }

    /// The image `url` names, an upload GitHub keeps behind its
    /// organisation's single sign-on: fetched by the signed URL GitHub
    /// renders for it in `repo`'s context, with no credential.
    async fn through_single_sign_on(
        &self,
        url: &Url,
        credential: &ForgeCredential,
        repo: &str,
    ) -> Result<Fetched, MediaFailure> {
        let key = (credential.scope().clone(), repo.to_owned(), url.to_string());
        let now = self.inner.clock.now();
        let kept = lock(&self.inner.media.kept).get(&key, now);
        let signed = match kept {
            Some(signed) => signed,
            None => {
                let answer = self
                    .call(
                        ApiRequest::send(
                            ForgeHost::github(),
                            reqwest::Method::POST,
                            "/markdown",
                            Some(serde_json::json!({
                                "text": format!("![]({url})"),
                                "mode": "gfm",
                                "context": repo,
                            })),
                        )
                        .priority(Priority::Interactive)
                        .pinned(credential.clone()),
                    )
                    .await?;
                let rendered = String::from_utf8_lossy(&answer.body).into_owned();
                let signed = first_image_source(&rendered)
                    .ok_or_else(|| refused("GitHub rendered no image for it"))?;
                // Re-read the credential now: one changed meanwhile keeps
                // nothing of the old one's.
                if self
                    .credential(&ForgeHost::github(), None)
                    .await
                    .is_ok_and(|now| now.scope() == credential.scope())
                {
                    lock(&self.inner.media.kept).insert(
                        key.clone(),
                        signed.clone(),
                        after(now, self.inner.media.ttl),
                        now,
                    );
                }
                signed
            }
        };
        let signed_url = admissible(&signed)?;
        let fetched = self.fetch(signed_url, None).await;
        if fetched.is_err() {
            lock(&self.inner.media.kept).remove(&key);
        }
        fetched
    }
}

/// What an image's URL answered.
enum Fetched {
    Image(Bytes),
    Html,
    Text(Bytes),
}

/// `text` as a URL the proxy may fetch: HTTPS, naming a host by name rather
/// than address, with no user in it. Which port it may name is its host's to
/// say ([`Forge::reach_of`]).
fn admissible(text: &str) -> Result<Url, MediaFailure> {
    let url = Url::parse(text.trim()).map_err(|_| refused("its URL could not be read"))?;
    if url.scheme() != "https" {
        return Err(refused("it is not fetched over HTTPS"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(refused("its URL names a user"));
    }
    let host = url.host_str().unwrap_or_default();
    let by_address = host.starts_with('[') || host.parse::<std::net::IpAddr>().is_ok();
    if host.is_empty() || by_address {
        return Err(refused("its URL names no host by name"));
    }
    Ok(url)
}

/// `url`'s host, and its port where it names one other than HTTPS's own:
/// what the proxy judges a URL's host by.
fn authority(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// Whether `authority` is the enterprise host `configured`, on its own port,
/// or one of the subdomains it isolates its media on, on that same port.
fn enterprise_media_of(configured: &ForgeHost, authority: &str) -> bool {
    let named = configured.as_str();
    if authority == named {
        return true;
    }
    let (name, port) = match named.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (named, None),
    };
    let (host, asked_port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    port == asked_port
        && host
            .strip_suffix(name)
            .and_then(|subdomain| subdomain.strip_suffix('.'))
            .is_some_and(|subdomain| ENTERPRISE_MEDIA_SUBDOMAINS.contains(&subdomain))
}

/// Whether a Git reference is a commit's full hash.
fn is_commit(reference: &str) -> bool {
    reference.len() == 40 && reference.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `text` is a Git LFS pointer in a file's place.
fn is_lfs_pointer(text: &[u8]) -> bool {
    text.starts_with(b"version https://git-lfs.github.com/spec/v1")
}

/// The type an image's own first bytes say it is, of the four Shaman shows.
fn sniffed(body: &[u8]) -> Option<&'static str> {
    if body.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if body.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if body.starts_with(b"GIF87a") || body.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if body.len() >= 12 && body.starts_with(b"RIFF") && &body[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The `src` of the first `<img>` in rendered HTML.
fn first_image_source(html: &str) -> Option<String> {
    let at = html.find("<img")?;
    let rest = &html[at..];
    let start = rest.find("src=\"")? + 5;
    let end = rest[start..].find('"')? + start;
    Some(
        rest[start..end]
            .replace("&amp;", "&")
            .replace("&quot;", "\"")
            .replace("&#39;", "'"),
    )
}

fn refused(why: &str) -> MediaFailure {
    MediaFailure::Refused(format!("the image was not fetched: {why}"))
}

fn not_an_image() -> MediaFailure {
    MediaFailure::NotAnImage
}

fn timed_out() -> MediaFailure {
    MediaFailure::Forge(ForgeError::new(
        ForgeErrorKind::UpstreamUnavailable,
        "the host took too long to answer the image",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_https_by_name_with_no_user_is_admissible() {
        assert!(admissible("https://github.com/user-attachments/assets/abc").is_ok());
        for refused in [
            "http://github.com/x.png",
            "https://user:pw@github.com/x.png",
            "https://token@github.com/x.png",
            "https://127.0.0.1/x.png",
            "https://[::1]/x.png",
            "file:///etc/passwd",
            "not a url",
        ] {
            assert!(admissible(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn an_enterprise_host_serves_media_on_its_own_port_and_its_media_subdomains_alone() {
        let ported = ForgeHost::parse("ghe.corp.example:8443").unwrap();
        let plain = ForgeHost::parse("ghe.corp.example").unwrap();
        // However a port is written, it is matched as a URL spells it.
        let default_port = ForgeHost::parse("ghe.corp.example:443").unwrap();
        let padded = ForgeHost::parse("ghe.corp.example:08443").unwrap();
        for (configured, authority, admitted) in [
            (&default_port, "media.ghe.corp.example", true),
            (&default_port, "ghe.corp.example", true),
            (&padded, "media.ghe.corp.example:8443", true),
            (&ported, "ghe.corp.example:8443", true),
            (&ported, "media.ghe.corp.example:8443", true),
            (&ported, "raw.ghe.corp.example:8443", true),
            (&ported, "ghe.corp.example", false),
            (&ported, "media.ghe.corp.example", false),
            (&ported, "ghe.corp.example:443", false),
            (&plain, "ghe.corp.example", true),
            (&plain, "avatars.ghe.corp.example", true),
            (&plain, "uploads.ghe.corp.example", false),
            (&plain, "pages.ghe.corp.example", false),
            (&plain, "gist.ghe.corp.example", false),
            (&plain, "evil.media.ghe.corp.example", false),
            (&plain, "mediaghe.corp.example", false),
            (&plain, "ghe.corp.example:8443", false),
            (&plain, "media.ghe.corp.example:8443", false),
        ] {
            assert_eq!(
                enterprise_media_of(configured, authority),
                admitted,
                "{configured} {authority}"
            );
        }
    }

    #[test]
    fn an_image_is_told_by_its_own_bytes() {
        assert_eq!(sniffed(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(sniffed(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(sniffed(b"GIF89a..."), Some("image/gif"));
        assert_eq!(sniffed(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(
            sniffed(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
            None
        );
        assert_eq!(sniffed(b"<html>"), None);
    }

    #[test]
    fn the_signed_url_is_read_from_rendered_markdown() {
        let html = "<p><a href=\"x\"><img src=\"https://private-user-images.githubusercontent.com/1/a.png?jwt=e.y&amp;s=1\" alt=\"image\"></a></p>";
        assert_eq!(
            first_image_source(html).as_deref(),
            Some("https://private-user-images.githubusercontent.com/1/a.png?jwt=e.y&s=1")
        );
        assert_eq!(first_image_source("<p>none</p>"), None);
    }
}
