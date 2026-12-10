//! What a Forge's users wrote, as it may leave this Server for an Agent
//! (ADR-0112): nothing in it a person reading it would not see, no credential
//! and no signed URL, and no more of it than is asked for.
//!
//! Anyone may write on a pull request, and a check prints what it likes, so
//! all of it is held to this as it is read; and again as it is told to an
//! Agent, since a Remote may send anything.

use shaman_text::{
    ansi::{AnsiScanner, FragmentRole},
    shown_text::{shown, unseen},
};

/// What stands where a credential was.
const WITHHELD: &str = "[credential withheld]";

/// How each of GitHub's tokens begins.
const TOKEN_PREFIXES: [&str; 6] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];
/// The fewest characters after its prefix that make a token of one.
const TOKEN_CHARS: usize = 16;

/// The parameters of a query that make a URL good by itself for what it
/// names, lower-cased.
const SIGNING_PARAMETERS: [&str; 10] = [
    "sig",
    "signature",
    "x-amz-signature",
    "x-amz-credential",
    "x-amz-security-token",
    "x-goog-signature",
    "jwt",
    "token",
    "access_token",
    "private_token",
];

/// `text` over as many lines as it was written: what terminals act on and
/// what nobody sees taken out, and no credential in it.
pub(crate) fn clean_block(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut lines = text.replace("\r\n", "\n");
    lines.push('\n');
    for fragment in AnsiScanner::default().feed(&lines) {
        match fragment.into_role() {
            FragmentRole::Text(text) => {
                clean.extend(text.chars().filter(|character| !unseen(*character)));
            }
            FragmentRole::Tab => clean.push('\t'),
            FragmentRole::LineBreak | FragmentRole::CarriageReturn => clean.push('\n'),
            FragmentRole::Sgr(_) | FragmentRole::Hyperlink(_) | FragmentRole::Invisible => {}
        }
    }
    masked(clean.trim_end())
}

/// `text` on one line within `most` characters, with nothing in it unseen
/// and no credential.
pub(crate) fn clean_line(text: &str, most: usize) -> String {
    let line = masked(&shown(text, usize::MAX));
    if line.chars().count() <= most {
        return line;
    }
    line.chars()
        .take(most.saturating_sub(1))
        .chain(['…'])
        .collect()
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

/// `text` with every token of GitHub's, every user a URL in it names, and
/// every query that signs one put out of sight.
pub(crate) fn masked(text: &str) -> String {
    without_tokens(&without_signatures(text))
}

fn without_tokens(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let found = TOKEN_PREFIXES
            .iter()
            .filter_map(|prefix| rest.find(prefix).map(|at| (at, *prefix)))
            .min_by_key(|(at, _)| *at);
        let Some((at, prefix)) = found else {
            masked.push_str(rest);
            return masked;
        };
        let after = at + prefix.len();
        let length = rest[after..]
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if length >= TOKEN_CHARS {
            masked.push_str(&rest[..at]);
            masked.push_str(WITHHELD);
            rest = &rest[after + length..];
        } else {
            masked.push_str(&rest[..after]);
            rest = &rest[after..];
        }
    }
}

/// Whether `character` ends a URL standing in prose or a log.
fn ends_a_url(character: char) -> bool {
    character.is_whitespace() || matches!(character, '"' | '\'' | '<' | '>' | '`' | '|' | '\\')
}

fn without_signatures(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let begins = at + "://".len();
        masked.push_str(&rest[..begins]);
        let url = &rest[begins..];
        let end = url.find(ends_a_url).unwrap_or(url.len());
        masked.push_str(&unsigned(&url[..end]));
        rest = &url[end..];
    }
    masked.push_str(rest);
    masked
}

/// `url`, what follows a URL's `://`, with no user in it, and no query where
/// that signs it.
fn unsigned(url: &str) -> String {
    let authority = url.find(['/', '?', '#']).unwrap_or(url.len());
    let url = match url[..authority].rfind('@') {
        Some(user) => format!("{WITHHELD}{}", &url[user..]),
        None => url.to_owned(),
    };
    let Some((page, query)) = url.split_once('?') else {
        return url;
    };
    let signs = query.split(['&', ';']).any(|parameter| {
        let name = parameter.split('=').next().unwrap_or_default();
        let name = name.to_ascii_lowercase();
        SIGNING_PARAMETERS.contains(&name.as_str())
    });
    if signs {
        format!("{page}?{WITHHELD}")
    } else {
        url
    }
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
