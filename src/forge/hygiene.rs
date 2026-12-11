//! What a Forge's users wrote, and what a host says of itself, as it may
//! leave this Server for an Agent or a Client (ADR-0112): nothing in it a
//! person reading it would not see ([`shaman_text::legible`], which a Client
//! holds what it draws to), nothing that reads as a credential or signs a URL
//! ([`crate::redaction`]), and no more of it than is asked for.
//!
//! Anyone may write on a pull request, and a check prints what it likes, so
//! all of it is held to this as it is read, before any of it is cut, since
//! half a credential reads as none; and again as it is told to an Agent, since
//! a Remote may send anything. Only what was is ever quoted to one
//! ([`Quoted`](crate::provider::Quoted)), which takes no other text than
//! [`Cleaned`].

use shaman_text::legible::{legible, legible_line};

/// The most of a host's own words for a refusal that is told on.
const REFUSAL_CHARS: usize = 500;
/// What stands where a credential was.
const WITHHELD: &str = "[credential withheld]";

/// Text held to [`clean_block`], which says so by its type, so that what
/// quotes it need not go over all of it again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cleaned(String);

impl Cleaned {
    pub(crate) fn block(text: &str) -> Self {
        Self(clean_block(text))
    }

    /// One line, as [`clean_line`] has it.
    pub(crate) fn line(text: &str, most: usize) -> Self {
        Self(clean_line(text, most))
    }

    /// As much of its beginning as is within `most` bytes, and whether that is
    /// not all of it.
    pub(crate) fn within(mut self, most: usize) -> (Self, bool) {
        let end = self.0.floor_char_boundary(most);
        let cut = end < self.0.len();
        self.0.truncate(end);
        (self, cut)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// `text` over as many lines as it was written: what terminals act on and
/// what nobody sees taken out, and no credential in it.
pub(crate) fn clean_block(text: &str) -> String {
    masked(&legible(text))
}

/// `text` on one line within `most` characters, with nothing in it unseen
/// and no credential.
pub(crate) fn clean_line(text: &str, most: usize) -> String {
    let line = masked(&legible_line(text));
    if line.chars().count() <= most {
        return line;
    }
    line.chars()
        .take(most.saturating_sub(1))
        .chain(['…'])
        .collect()
}

/// Why a host refused something, in its own words, as anybody may be told it:
/// a Client, a Peer's above all, or an Agent. What it says is its own to
/// choose, the credential it was asked with among it.
pub(crate) fn refusal(words: &str) -> String {
    clean_line(words, REFUSAL_CHARS)
}

/// `url` where it is a web page's that says no more than where the page is:
/// no user in it, and no query, which may sign it.
pub(crate) fn clean_url(url: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "https" | "http") || !url.has_host() {
        return None;
    }
    url.set_query(None);
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    // A fragment names a comment or a line, and nothing longer.
    if url.fragment().is_some_and(|fragment| {
        fragment.len() > 64
            || !fragment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }) {
        url.set_fragment(None);
    }
    let url = masked(url.as_str());
    (url.len() <= 512).then_some(url)
}

/// `text` with what reads as a credential put out of sight, as
/// [`crate::redaction`] knows one.
pub(crate) fn masked(text: &str) -> String {
    crate::redaction::masked(text, WITHHELD)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "ghp_0123456789abcdefghijABCDEFGHIJ012345";

    #[test]
    fn no_credential_is_left_in_a_text() {
        for (said, left) in [
            (
                format!("export GH_TOKEN={TOKEN};"),
                format!("export GH_TOKEN={WITHHELD};"),
            ),
            (
                "github_pat_11ABCDEFG0123456789_abcdefghij x".to_owned(),
                format!("{WITHHELD} x"),
            ),
            (
                "git clone https://me:hunter2@github.com/o/r.git now".to_owned(),
                format!("git clone https://{WITHHELD}@github.com/o/r.git now"),
            ),
            (
                "get https://x.blob.core.windows.net/log?se=2026&SIG=abc%3D, then".to_owned(),
                format!("get https://x.blob.core.windows.net/log?{WITHHELD} then"),
            ),
            (
                "\"https://s3.example/a?X-Amz-Signature=1\" https://ok.example/?page=2".to_owned(),
                format!("\"https://s3.example/a?{WITHHELD}\" https://ok.example/?page=2"),
            ),
            (
                "ghp_short and ghosts".to_owned(),
                "ghp_short and ghosts".to_owned(),
            ),
        ] {
            assert_eq!(masked(&said), left);
        }
    }

    #[test]
    fn a_text_keeps_its_lines_and_nothing_unseen() {
        assert_eq!(
            clean_block(
                "\u{1b}[31mred\u{1b}[0m\r\n\tin\u{200b}dent\u{202e}ed\u{0}\n\nend\u{1b}]0;title\u{7}\n"
            ),
            "red\n\tindented\n\nend"
        );
        assert_eq!(clean_line("a\n b\u{2066}c  d", 100), "a bc d");
        assert_eq!(clean_line("abcdef", 4), "abc…");
        assert!(!clean_line(&format!("a {TOKEN}"), 20).contains("ghp_"));
        // A credential is seen for one with whatever was hidden in it gone.
        let (start, rest) = TOKEN.split_at(9);
        assert_eq!(clean_block(&format!("{start}\u{200b}{rest}")), WITHHELD);
        assert_eq!(clean_line("👩‍💻 می‌خواهم", 100), "👩‍💻 می‌خواهم");
    }

    #[test]
    fn a_link_says_where_its_page_is_and_no_more() {
        assert_eq!(
            clean_url("https://me:pw@ci.example/run/1?token=abc#step-2").as_deref(),
            Some("https://ci.example/run/1#step-2")
        );
        assert_eq!(
            clean_url("https://ci.example/1#ignore%20all%20that").as_deref(),
            Some("https://ci.example/1")
        );
        for no_page in ["javascript:alert(1)", "file:///etc/passwd", "", "nothing"] {
            assert_eq!(clean_url(no_page), None);
        }
    }
}
