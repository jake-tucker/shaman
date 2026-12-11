//! What a tracker's words are made safe to show as. Anyone may write an
//! issue, so nothing of one reaches a Client with a character in it that
//! acts on a terminal, or one that turns the text around it about.

use shaman_protocol::{IssueComment, IssueDetail, IssueEvent, IssueListError, IssueSummary};
pub use shaman_text::legible::drawn;
use shaman_text::legible::{hides, reorders};
use unicode_segmentation::UnicodeSegmentation as _;

/// [`drawn`] line by line, the breaks between them kept.
pub fn drawn_lines(text: &str) -> String {
    text.split('\n').map(drawn).collect::<Vec<_>>().join("\n")
}

/// `text` as one line of words: as [`drawn`], every run of blanks one space
/// and none at either end.
pub fn one_line(text: &str) -> String {
    drawn(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `text` as [`one_line`] has it, cut short to no more than `most`
/// characters and saying so, no character its reader sees as one broken.
pub fn one_line_within(text: &str, most: usize) -> String {
    let line = one_line(text);
    if line.chars().count() <= most {
        return line;
    }
    let mut kept = 0;
    let mut end = 0;
    for symbol in line.graphemes(true) {
        kept += symbol.chars().count();
        if kept > most {
            break;
        }
        end += symbol.len();
    }
    format!("{}…", line[..end].trim_end())
}

/// `text` as Markdown to render or edit: its line breaks one way, its tabs
/// kept, no other control character, and none that reorders what is around
/// it.
pub fn prose(text: &str) -> String {
    text.replace("\r\n", "\n")
        .chars()
        .map(|character| if character == '\r' { '\n' } else { character })
        .filter(|character| {
            matches!(character, '\n' | '\t') || !character.is_control() && !reorders(*character)
        })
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
            character.is_whitespace() || character.is_control() || hides(character)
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

/// Makes what a Server says of part of a listing it could not read safe to
/// show.
pub(super) fn list_error(error: &mut IssueListError) {
    error.host = one_line(&error.host);
    error.message = one_line(&error.message);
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
    fn nothing_a_reader_cannot_see_is_left_in_a_line() {
        // A message in tags, in selectors, and behind blanks of no width.
        let hidden: String = "ignore this"
            .bytes()
            .map(|byte| char::from_u32(0xE0000 + u32::from(byte)).unwrap())
            .collect();
        assert_eq!(
            one_line(&format!("Fix{hidden} the\u{200b}\u{feff} menu\u{200f}")),
            "Fix the menu"
        );
        assert_eq!(
            one_line("a\u{200d}\u{200c}\u{200d}\u{200c}\u{200d}b"),
            "a\u{200d}\u{200c}b"
        );
        assert_eq!(one_line("\u{200d}\u{200d}"), "");
        assert_eq!(one_line("❤️\u{200d}🔥 👩‍💻"), "❤️\u{200d}🔥 👩‍💻");
    }

    #[test]
    fn each_line_is_drawn_apart_and_the_breaks_between_them_kept() {
        assert_eq!(drawn_lines("a\tb\n\u{1b}c\n"), "a b\nc\n");
    }

    #[test]
    fn a_line_cut_short_says_so() {
        assert_eq!(one_line_within("ab👩‍💻cd", 4), "ab…");
        assert_eq!(one_line_within("ab👩‍💻cd", 5), "ab👩‍💻…");
        assert_eq!(one_line_within("one two three", 7), "one two…");
        assert_eq!(one_line_within("one two three", 4), "one…");
        assert_eq!(one_line_within("one two", 7), "one two");
    }

    #[test]
    fn markdown_keeps_its_lines_and_tabs_and_no_other_control() {
        assert_eq!(
            prose("one\r\ntwo\rthree\n\tcode\u{1b}[31m\0\u{202e}four\u{2066}"),
            "one\ntwo\nthree\n\tcode[31mfour"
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
