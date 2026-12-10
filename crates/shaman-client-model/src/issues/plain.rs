//! What a tracker's words are made safe to show as. Anyone may write an
//! issue, so nothing of one reaches a Client with a character in it that
//! acts on a terminal, or one that turns the text around it about.

use shaman_protocol::{IssueComment, IssueDetail, IssueEvent, IssueSummary};

/// Whether `character` reorders the text around it: the embeddings,
/// overrides and isolates a title could pass itself off as another with.
const fn reorders(character: char) -> bool {
    matches!(character, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `text` as one line of plain words: every run of line breaks and other
/// blanks one space, and no other control or reordering character at all.
pub fn one_line(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for character in text.trim().chars() {
        if character.is_whitespace() {
            if !plain.ends_with(' ') {
                plain.push(' ');
            }
        } else if !character.is_control() && !reorders(character) {
            plain.push(character);
        }
    }
    plain
}

/// `text` as Markdown to render or edit: its line breaks one way, its tabs
/// kept, and no other control character.
pub fn prose(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|character| if character == '\r' { '\n' } else { character })
        .filter(|character| matches!(character, '\n' | '\t') || !character.is_control())
        .collect()
}

/// `url` where a Client may open it or hand it to a terminal as a link: an
/// `http` or `https` address with no blank or control character in it.
pub fn web_url(url: &str) -> Option<&str> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let web = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http");
    let clean = !rest.is_empty()
        && !url.chars().any(|character| {
            character.is_whitespace() || character.is_control() || reorders(character)
        });
    (web && clean).then_some(url)
}

/// `url` as [`web_url`] allows it, or nothing.
fn kept_url(url: &mut String) {
    *url = web_url(url).unwrap_or_default().to_owned();
}

/// Makes what `summary` says safe to show. What names something to its
/// tracker — a label, a login, a state — is left as the tracker spells it,
/// since it is sent back to it, and is made plain where it is shown.
pub(super) fn summary(summary: &mut IssueSummary) {
    summary.title = one_line(&summary.title);
    summary.display_key = one_line(&summary.display_key);
    kept_url(&mut summary.url);
}

pub(super) fn comment(comment: &mut IssueComment) {
    comment.body = prose(&comment.body);
    comment.url = comment.url.take().filter(|url| web_url(url).is_some());
}

fn event(event: &mut IssueEvent) {
    event.source_url = event.source_url.take().filter(|url| web_url(url).is_some());
}

/// Makes what `detail` says safe to show, as [`summary`] does.
pub(super) fn detail(detail: &mut IssueDetail) {
    summary(&mut detail.summary);
    detail.body = prose(&detail.body);
    detail.comments.iter_mut().for_each(comment);
    detail.timeline.iter_mut().for_each(event);
    for pull_request in &mut detail.linked_pull_requests {
        pull_request.title = one_line(&pull_request.title);
        pull_request.display_key = one_line(&pull_request.display_key);
        kept_url(&mut pull_request.url);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_keeps_its_words_and_nothing_that_acts_on_a_terminal() {
        assert_eq!(
            one_line("  Fix\u{1b}]8;;https://evil.test\u{7} the\r\n\tmenu\u{202e}txt\u{9b}31m "),
            "Fix]8;;https://evil.test the menutxt31m"
        );
        assert_eq!(one_line("日本語 — ok 👍🏽"), "日本語 — ok 👍🏽");
    }

    #[test]
    fn markdown_keeps_its_lines_and_tabs_and_no_other_control() {
        assert_eq!(
            prose("one\r\ntwo\rthree\n\tcode\u{1b}[31m\0"),
            "one\ntwo\nthree\n\tcode[31m"
        );
    }

    #[test]
    fn only_a_clean_web_address_is_opened() {
        assert_eq!(
            web_url(" https://github.com/acme/widgets/issues/1 "),
            Some("https://github.com/acme/widgets/issues/1")
        );
        for refused in [
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://",
            "https://a.test/\u{1b}]8;;",
            "https://a.test/ b",
            "mailto:someone@a.test",
            "acme/widgets",
        ] {
            assert_eq!(web_url(refused), None, "{refused:?}");
        }
    }
}
