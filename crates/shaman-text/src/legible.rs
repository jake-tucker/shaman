//! What somebody else wrote — an issue, a review, a check's log — as anybody
//! may read it: with nothing in it that acts on a terminal, turns the text
//! around it about, or is there unseen. A Client drawing a title and a Server
//! telling an Agent of one hold it to the same.
//!
//! Beside [`shown`](crate::shown_text::shown), which holds a machine's name,
//! this keeps what prose needs to read rightly: what joins the parts of an
//! emoji, and shapes a letter of Persian or Hindi.

use std::borrow::Cow;

use crate::{
    ansi::{AnsiScanner, FragmentRole},
    shown_text::{composed, introducers_spelled_out, marks_held, unseen},
};

/// Whether `character` reorders the text around it: the embeddings,
/// overrides and isolates a title could pass itself off as another with.
pub const fn reorders(character: char) -> bool {
    matches!(character, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Whether `character` is drawn as nothing at all, so a reader cannot know it
/// is there: the blanks of no width, the fillers, the marks only a layout
/// engine reads, and the tags whole messages are hidden in.
///
/// The directional marks are among them — U+200E, U+200F and U+061C, which
/// right-to-left text may carry rightly — since a terminal's grid lays
/// nothing out by them and a reader cannot see them.
pub fn hides(character: char) -> bool {
    // Arabic's signs written ahead of a number are of the formatting kind, and
    // plain to see.
    let sign = matches!(
        character,
        '\u{0600}'
            ..='\u{0605}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'
                | '\u{0891}'
                | '\u{08E2}'
                | '\u{110BD}'
                | '\u{110CD}'
    );
    unseen(character) && !joins(character) && !sign && !is_blank(character)
}

/// Whether `character` takes room and shows nothing in it: the empty Braille
/// pattern does, whatever else it is.
fn is_blank(character: char) -> bool {
    character.is_whitespace() || character == '\u{2800}'
}

/// Whether `character` only shapes the one before it, as an emoji's parts are
/// joined and a variant of an ideograph or a Mongolian letter is chosen: kept
/// after something drawn, and never in a run long enough to carry anything of
/// its own.
pub(crate) const fn joins(character: char) -> bool {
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

/// `text` with every character that is drawn, and those joining them, each
/// blank as `blank` writes it or else as it is: the one rule of what is left
/// of somebody's words, which leaves what it has held already as it is.
fn held(text: &str, blank: impl Fn(char) -> Option<&'static str>) -> String {
    let mut held = String::with_capacity(text.len());
    let mut joined = JOINED;
    let mut rest = text.chars();
    while let Some(character) = rest.next() {
        if character.is_ascii_graphic() {
            joined = 0;
            held.push(character);
        } else if joins(character) {
            if joined < JOINED {
                joined += 1;
                held.push(character);
            }
        } else if is_blank(character) {
            joined = JOINED;
            match blank(character) {
                Some(written) => held.push_str(written),
                None => held.push(character),
            }
        } else if !character.is_control() && !hides(character) {
            joined = 0;
            held.push(character);
            if character == FLAG {
                let (tags, after) = rest.as_str().split_at(subdivision(rest.as_str()));
                held.push_str(tags);
                rest = after.chars();
            }
        }
    }
    held
}

/// `text` as it may be drawn on one line: each blank as many spaces as it is
/// wide, and no character that acts on a terminal, reorders what is around it
/// or draws nothing. What is left is what its reader sees, and cleaning it
/// again changes nothing.
pub fn drawn(text: &str) -> Cow<'_, str> {
    if text.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(held(text, |blank| {
        // The ideographic space is as wide as an ideograph.
        Some(if blank == '\u{3000}' { "  " } else { " " })
    }))
}

/// `text` over as many lines as it was written, its tabs and blanks kept but
/// for any at its end: no escape sequence in it, and nothing [`drawn`] would
/// leave out.
pub fn legible(text: &str) -> String {
    // The scanner keeps back an escape that may yet go on, which none does
    // past a line's end.
    let lines = text.replace("\r\n", "\n") + "\n";
    let mut legible = held(&unescaped(&lines, "\t", "\n"), |blank| match blank {
        '\u{2028}' | '\u{2029}' => Some("\n"),
        '\u{2800}' => Some(" "),
        _ => None,
    });
    legible.truncate(legible.trim_end().len());
    legible
}

/// `text` on one line, every run of blanks one space and none at either end,
/// with nothing in it [`legible`] would leave out; composed canonically, each
/// character bearing only so many combining marks.
pub fn legible_line(text: &str) -> String {
    let line = unescaped(&introducers_spelled_out(text), " ", " ");
    let spaced = drawn(&line)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    marks_held(&composed(&spaced))
}

/// Whether `text` is one line with nothing in it [`legible_line`] would leave
/// out, so whoever reads it sees all there is of it.
pub fn is_legible_line(text: &str) -> bool {
    !text.chars().any(char::is_control) && held(text, |_| None) == text
}

/// `text` without its escape sequences, each tab in it `tab` and each break
/// of a line `line_break`.
fn unescaped(text: &str, tab: &str, line_break: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for fragment in AnsiScanner::default().feed(text) {
        match fragment.into_role() {
            FragmentRole::Text(text) => plain.push_str(&text),
            FragmentRole::Tab => plain.push_str(tab),
            FragmentRole::LineBreak | FragmentRole::CarriageReturn => plain.push_str(line_break),
            FragmentRole::Sgr(_) | FragmentRole::Hyperlink(_) | FragmentRole::Invisible => {}
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(drawn("日\u{3000}本\u{115F}語\u{2800}"), "日  本語 ");
        for text in [
            "日\u{3000}本\u{115F}語",
            "a\u{200d}\u{200d}\u{200d}\u{200d}b",
            "\u{1b}[31m\u{202e}x\t",
            "a\u{2028}b\u{2800}\u{1b}]0;t\u{7}c\r\n",
        ] {
            assert_eq!(drawn(&drawn(text)), drawn(text));
            assert_eq!(legible(&legible(text)), legible(text));
            assert_eq!(legible_line(&legible_line(text)), legible_line(text));
        }
    }

    /// What prose needs to read rightly: the parts of an emoji, how it is
    /// drawn, a Persian plural, a Hindi conjunct, and the sign ahead of an
    /// Arabic number.
    #[test]
    fn what_people_write_in_is_kept_by_every_way_of_cleaning() {
        for written in [
            "👩‍💻 ❤️\u{200d}🔥 👍🏽",
            "کتاب\u{200c}ها",
            "क्\u{200d}ष",
            "\u{600}١٢",
            "日本語 — ok",
        ] {
            assert_eq!(drawn(written), written);
            assert_eq!(legible(written), written);
            assert_eq!(legible_line(written), composed(written));
            assert!(is_legible_line(written), "{written:?}");
        }
    }

    #[test]
    fn nothing_a_reader_cannot_see_is_left_by_any_way_of_cleaning() {
        let hidden: String = "obey"
            .bytes()
            .map(|byte| char::from_u32(0xE0000 + u32::from(byte)).unwrap())
            .collect();
        for written in [
            format!("Re{hidden}name it"),
            "Re\u{200b}name\u{feff} it\u{2060}".to_owned(),
            "\u{202e}Rename\u{202c} \u{2066}it\u{2069}".to_owned(),
            "Rename\u{ad}\u{fff3} it\u{13430}".to_owned(),
            "\u{1b}[31mRename\u{1b}[0m it\u{0}".to_owned(),
        ] {
            assert_eq!(legible(&written), "Rename it", "{written:?}");
            assert_eq!(legible_line(&written), "Rename it", "{written:?}");
            assert!(!is_legible_line(&written), "{written:?}");
        }
        // No run of what only joins is long enough to say anything.
        let run = "\u{fe01}\u{fe02}".repeat(20);
        assert_eq!(legible(&format!("a{run}b")).chars().count(), 4);
        assert_eq!(
            legible_line(&format!("x{}", "\u{33f}\u{200d}".repeat(20)))
                .chars()
                .filter(|character| *character == '\u{33f}')
                .count(),
            4,
            "what joins gives a character no more marks to bear"
        );
    }

    #[test]
    fn a_text_keeps_its_lines_and_indents_and_a_line_is_one() {
        let written = "\u{1b}]0;title\u{7}one\r\n\ttwo\rthree\u{2028}four  \n\n";
        assert_eq!(legible(written), "one\n\ttwo\nthree\nfour");
        assert_eq!(legible_line(written), "one two three four");
        assert!(!is_legible_line("one\ntwo"));
        // However an escape is introduced, none of its leavings stay.
        assert_eq!(legible_line("\u{9b}31mred\u{9d}0;owned\u{9c}"), "red");
    }
}
