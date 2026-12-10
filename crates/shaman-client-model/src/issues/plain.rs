//! What a tracker's words are made safe to show as. Anyone may write an
//! issue, so nothing of one reaches a Client with a character in it that
//! acts on a terminal, or one that turns the text around it about.

use std::borrow::Cow;

use shaman_protocol::{IssueComment, IssueDetail, IssueEvent, IssueListError, IssueSummary};
use unicode_segmentation::UnicodeSegmentation as _;

/// Whether `character` reorders the text around it: the embeddings,
/// overrides and isolates a title could pass itself off as another with.
const fn reorders(character: char) -> bool {
    matches!(character, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Whether `character` is drawn as nothing at all, so a reader cannot know it
/// is there: the blanks of no width, the fillers, the marks only a layout
/// engine reads, and the tags whole messages are hidden in.
///
/// The directional marks are among them — U+200E, U+200F and U+061C, which
/// right-to-left text may carry rightly — since a terminal's grid lays
/// nothing out by them and a reader cannot see them.
const fn hides(character: char) -> bool {
    matches!(character,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180E}' | '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{2060}'..='\u{2065}'
        | '\u{206A}'..='\u{206F}' | '\u{3164}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FFF9}'..='\u{FFFB}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E00FF}' | '\u{E01F0}'..='\u{E0FFF}')
}

/// Whether `character` only shapes the one before it, as an emoji's parts are
/// joined and a variant of an ideograph or a Mongolian letter is chosen: kept
/// after something drawn, and never in a run long enough to carry anything of
/// its own.
const fn joins(character: char) -> bool {
    matches!(character,
        '\u{200C}' | '\u{200D}' | '\u{180B}'..='\u{180D}' | '\u{180F}' | '\u{FE00}'..='\u{FE0F}'
        | '\u{E0100}'..='\u{E01EF}')
}

/// How many characters that only join may follow one that is drawn.
const JOINED: u8 = 2;

/// The black flag the tags of a subdivision's follow: 🏴󠁧󠁢󠁳󠁣󠁴󠁿.
const FLAG: char = '\u{1F3F4}';
/// The tag a subdivision's flag ends with.
const FLAG_END: char = '\u{E007F}';

/// The subdivisions with a flag of their own: England, Scotland and Wales,
/// the only ones Unicode recommends and fonts draw.
const SUBDIVISIONS: [&str; 3] = ["gbeng", "gbsct", "gbwls"];

/// How many bytes of `text`, which follows a [`FLAG`], are the tags naming a
/// subdivision that has a flag, their end among them. Any others are drawn
/// as nothing, so they are hidden words as tags after anything else are.
fn subdivision(text: &str) -> usize {
    SUBDIVISIONS
        .into_iter()
        .find_map(|name| {
            let mut rest = text;
            for letter in name.chars() {
                rest = rest.strip_prefix(char::from_u32(0xE0000 + u32::from(letter))?)?;
            }
            Some(text.len() - rest.strip_prefix(FLAG_END)?.len())
        })
        .unwrap_or(0)
}

/// `text` as a Client may draw it on one line: each blank as many spaces as
/// it is wide, and no character that acts on a terminal, reorders what is
/// around it or draws nothing. What is left is what its reader sees, and
/// cleaning it again changes nothing.
pub fn drawn(text: &str) -> Cow<'_, str> {
    if text.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
        return Cow::Borrowed(text);
    }
    let mut drawn = String::with_capacity(text.len());
    let mut joined = JOINED;
    let mut rest = text.chars();
    while let Some(character) = rest.next() {
        if joins(character) {
            if joined < JOINED {
                joined += 1;
                drawn.push(character);
            }
        } else if character.is_whitespace() {
            joined = JOINED;
            drawn.push(' ');
            // The ideographic space is as wide as an ideograph.
            if character == '\u{3000}' {
                drawn.push(' ');
            }
        } else if !character.is_control() && !reorders(character) && !hides(character) {
            joined = 0;
            drawn.push(character);
            if character == FLAG {
                let (tags, after) = rest.as_str().split_at(subdivision(rest.as_str()));
                drawn.push_str(tags);
                rest = after.chars();
            }
        }
    }
    Cow::Owned(drawn)
}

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
            character.is_whitespace()
                || character.is_control()
                || reorders(character)
                || hides(character)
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
    fn what_shapes_a_character_is_kept_and_what_only_hides_is_not() {
        let tags = |letters: &str| -> String {
            letters
                .bytes()
                .map(|byte| char::from_u32(0xE0000 + u32::from(byte)).unwrap())
                .collect()
        };
        let scotland = format!("\u{1F3F4}{}\u{E007F}", tags("gbsct"));
        for kept in [
            scotland.as_str(),
            // An ideograph's variant, and a Mongolian letter's.
            "葛\u{E0100}城",
            "ᠠ\u{180B}ᠡ",
        ] {
            assert_eq!(drawn(kept), kept);
        }
        for (hidden, left) in [
            // Letters, digits or both that name no flag anything draws.
            (format!("\u{1F3F4}{}\u{E007F}x", tags("usca")), "\u{1F3F4}x"),
            (
                format!("\u{1F3F4}{}\u{E007F}x", tags("123456")),
                "\u{1F3F4}x",
            ),
            // Not ended, ended too late, and after no flag.
            (format!("\u{1F3F4}{}x", tags("gbsct")), "\u{1F3F4}x"),
            (
                format!("\u{1F3F4}{}\u{E007F}x", tags("ignoreall")),
                "\u{1F3F4}x",
            ),
            (format!("a{}\u{E007F}", tags("gbsct")), "a"),
            ("a\u{FFF9}b\u{FFFA}c\u{FFFB}".to_owned(), "abc"),
            ("a\u{1BCA0}\u{1BCA3}\u{1D173}\u{1D17A}b".to_owned(), "ab"),
            ("a\u{180E}\u{200E}\u{200F}\u{061C}b".to_owned(), "ab"),
        ] {
            assert_eq!(drawn(&hidden), left);
        }
    }

    #[test]
    fn cleaning_twice_is_cleaning_once_and_a_blank_keeps_its_width() {
        assert_eq!(drawn("日\u{3000}本\u{115F}語"), "日  本語");
        for text in [
            "日\u{3000}本\u{115F}語",
            "a\u{200d}\u{200d}\u{200d}\u{200d}b",
            "\u{1b}[31m\u{202e}x\t",
        ] {
            assert_eq!(drawn(&drawn(text)), drawn(text));
        }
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
