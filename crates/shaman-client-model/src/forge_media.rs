//! Images an issue or pull request shows, fetched through the Server that
//! reaches their Forge Host (`GET /v1/forge/media`, ADR-0109), apart from a
//! Transcript's own pictures: what names one and its fetch, and what a
//! Client calls it where it draws a link in its place.

use std::{fmt, sync::Arc};

use shaman_protocol::{ForgeErrorKind, ForgeMediaQuery, Outlook, SessionTimestamp};

use crate::pictures::percent_decode_utf8;

/// One image a Forge serves, and the Server it is fetched through, whose own
/// credentials fetch it: the same URL read through another Server is another
/// image, since that Server may see what this one may not.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct ForgeMedia {
    pub origin: Outlook,
    /// The URL as the Forge wrote it.
    pub url: String,
    /// The repository whose issue or pull request names it, `owner/name`,
    /// where known.
    pub repo: Option<String>,
}

/// Names the URL without its query, which may hold a signature that is
/// enough to fetch the image by.
impl fmt::Debug for ForgeMedia {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ForgeMedia")
            .field("origin", &self.origin)
            .field("url", &self.address())
            .field("repo", &self.repo)
            .finish()
    }
}

impl ForgeMedia {
    /// What its Server is asked.
    pub fn query(&self) -> ForgeMediaQuery {
        ForgeMediaQuery {
            url: self.url.clone(),
            repo: self.repo.clone(),
        }
    }

    fn address(&self) -> &str {
        self.url
            .split_once(['?', '#'])
            .map_or(self.url.as_str(), |(address, _)| address)
    }

    /// What the image is called: the words its author gave for it, else its
    /// file's name, else that it is an image.
    pub fn name(&self, alt: &str) -> String {
        let alt = alt.split_whitespace().collect::<Vec<_>>().join(" ");
        if !alt.is_empty() {
            return alt;
        }
        self.address()
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .and_then(|(_, path)| path.trim_end_matches('/').rsplit('/').next())
            .map(percent_decode_utf8)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "image".to_owned())
    }

    /// Where a browser is sent for it, where it is an address one opens: a
    /// body's author may write any URL at all as an image's.
    pub fn link(&self) -> Option<&str> {
        let scheme = self.url.split_once("://")?.0;
        (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            .then_some(self.url.as_str())
    }
}

/// Which fetch of an image an answer is to, so one asked for before a run
/// ended never lands in the place of the one that replaced it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ForgeMediaRequest(u64);

impl ForgeMediaRequest {
    /// The `sequence`th fetch a Client asked for, which no other is.
    pub const fn numbered(sequence: u64) -> Self {
        Self(sequence)
    }
}

/// An image's bytes as its Server passed them on. Its `Debug` says only how
/// many there are.
#[derive(Clone, Eq, PartialEq)]
pub struct ForgeMediaBytes(pub Arc<[u8]>);

impl fmt::Debug for ForgeMediaBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "ForgeMediaBytes({} bytes)", self.0.len())
    }
}

/// Why an image was not fetched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForgeMediaFailure {
    /// Its Server passes it on to nobody: it is no image one may be drawn
    /// from, it is too large, or its address is none a Server fetches.
    Refused,
    /// The Forge would not give it, or could not then.
    Forge(ForgeErrorKind),
    /// Its Server was not reached, or could not answer.
    Unanswered,
}

/// When an image that was not fetched may be asked for again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaRetry {
    /// It would only come to the same.
    Never,
    /// Once it is next shown, from this moment on.
    From(SessionTimestamp),
}

/// How long after a first failure an image is asked for again, doubled for
/// each that follows it, and the longest that grows to.
const FIRST_RETRY_MS: u64 = 15_000;
const LONGEST_RETRY_MS: u64 = 5 * 60_000;

impl ForgeMediaFailure {
    /// When an image that failed so at `now`, having failed `before` times
    /// already, may be asked for again: a rate limit's own moment where it
    /// is the later. A sign-in or a host's being off is the reader's to put
    /// right, so what either kept back is asked for again too.
    pub fn retry(self, now: SessionTimestamp, before: u32) -> MediaRetry {
        let wait = FIRST_RETRY_MS
            .saturating_mul(1 << before.min(16))
            .min(LONGEST_RETRY_MS);
        let soonest = now.0.saturating_add(wait);
        match self {
            Self::Refused
            | Self::Forge(ForgeErrorKind::NotFound | ForgeErrorKind::UnsupportedHostFeature) => {
                MediaRetry::Never
            }
            Self::Forge(ForgeErrorKind::RateLimited {
                retry_at: Some(retry_at),
                ..
            }) => MediaRetry::From(SessionTimestamp(soonest.max(retry_at.0))),
            Self::Forge(_) | Self::Unanswered => MediaRetry::From(SessionTimestamp(soonest)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_may_yet_be_fetched_is_asked_for_again_and_what_never_will_be_is_not() {
        let now = SessionTimestamp(1_000_000);
        let from = |at: u64| MediaRetry::From(SessionTimestamp(at));
        for never in [
            ForgeMediaFailure::Refused,
            ForgeMediaFailure::Forge(ForgeErrorKind::NotFound),
            ForgeMediaFailure::Forge(ForgeErrorKind::UnsupportedHostFeature),
        ] {
            assert_eq!(never.retry(now, 0), MediaRetry::Never, "{never:?}");
        }
        for later in [
            ForgeMediaFailure::Unanswered,
            ForgeMediaFailure::Forge(ForgeErrorKind::UpstreamUnavailable),
            ForgeMediaFailure::Forge(ForgeErrorKind::NotConfigured),
        ] {
            assert_eq!(later.retry(now, 0), from(1_015_000), "{later:?}");
            assert_eq!(later.retry(now, 1), from(1_030_000), "{later:?}");
            assert_eq!(later.retry(now, 40), from(1_300_000), "{later:?}");
        }
        let limited = |at: Option<u64>| {
            ForgeMediaFailure::Forge(ForgeErrorKind::RateLimited {
                retry_at: at.map(SessionTimestamp),
                secondary: false,
            })
        };
        assert_eq!(limited(Some(2_000_000)).retry(now, 0), from(2_000_000));
        assert_eq!(limited(Some(1_000_001)).retry(now, 0), from(1_015_000));
        assert_eq!(limited(None).retry(now, 0), from(1_015_000));
    }

    fn media(url: &str) -> ForgeMedia {
        ForgeMedia {
            origin: Outlook::Local,
            url: url.to_owned(),
            repo: None,
        }
    }

    #[test]
    fn an_image_is_called_by_its_author_s_words_else_by_its_file() {
        let shot = media("https://github.com/o/r/raw/main/docs/a%20shot.png?raw=1#top");
        assert_eq!(shot.name("  The new\n sheet "), "The new sheet");
        assert_eq!(shot.name(" "), "a shot.png");
        assert_eq!(media("https://github.com").name(""), "image");
        assert_eq!(media("https://github.com/").name(""), "image");
    }

    #[test]
    fn only_a_web_address_is_one_a_browser_is_sent_to() {
        assert_eq!(
            media("HTTPS://github.com/a.png").link(),
            Some("HTTPS://github.com/a.png")
        );
        for url in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "a.png",
            "shell://x",
        ] {
            assert_eq!(media(url).link(), None, "{url}");
        }
    }

    #[test]
    fn a_signature_in_a_url_is_shown_by_no_debug() {
        let signed = media("https://private-user-images.githubusercontent.com/1/2.png?jwt=secret");
        let shown = format!("{signed:?}");
        assert!(shown.contains("/1/2.png"), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
        assert_eq!(
            format!("{:?}", ForgeMediaBytes(Arc::from([1, 2, 3]))),
            "ForgeMediaBytes(3 bytes)"
        );
    }
}
