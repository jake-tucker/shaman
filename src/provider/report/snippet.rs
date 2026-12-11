//! The start of what somebody wrote on a Forge, on one line: GitHub renders
//! Markdown with HTML in it, so a tag in its prose is how the words look
//! rather than any of them, while one in code is what the code says.

use crate::forge::hygiene::{clean_block, clean_line};

/// The most characters of what somebody wrote a snippet carries.
pub(super) const SNIPPET_CHARS: usize = 200;

/// The tags GitHub renders, lower-case alone, as `Promise<T>` is a type.
const TAGS: &[&str] = &[
    "a",
    "abbr",
    "b",
    "blockquote",
    "br",
    "caption",
    "cite",
    "code",
    "dd",
    "del",
    "details",
    "div",
    "dl",
    "dt",
    "em",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "mark",
    "ol",
    "p",
    "picture",
    "pre",
    "q",
    "s",
    "samp",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "tt",
    "ul",
    "var",
];

/// `body` on one line, its markup taken out of its prose, cut to
/// [`SNIPPET_CHARS`].
pub(super) fn snippet(body: &str) -> String {
    // Cleaned as it was written, since a private key is known by its lines.
    let body = clean_block(body);
    cut(&without_markup(&without_comments(&body)), SNIPPET_CHARS)
}

/// `text` on one line, as [`clean_line`] holds what anybody wrote: no
/// character in it a person reading it would not see, whether it moves the
/// rest about or spells something out to an Agent alone, and no credential.
/// Cut to `most` characters, the last three saying that it was.
pub(super) fn cut(text: &str, most: usize) -> String {
    let text = clean_line(text, usize::MAX);
    if text.chars().count() <= most {
        return text;
    }
    let kept = text.chars().take(most.saturating_sub(3));
    kept.chain("...".chars()).collect()
}

/// `body` with every `<!-- … -->` a space.
fn without_comments(body: &str) -> String {
    let mut text = String::with_capacity(body.len());
    let mut rest = body;
    while let Some((before, comment)) = rest.split_once("<!--") {
        let Some((_, after)) = comment.split_once("-->") else {
            break;
        };
        text.push_str(before);
        text.push(' ');
        rest = after;
    }
    text + rest
}

/// `body` with the tags of its prose taken out, its blocks of code, fenced
/// or indented, as they are.
fn without_markup(body: &str) -> String {
    let mut text = String::with_capacity(body.len());
    let mut prose = String::new();
    let mut fence = None::<(char, usize)>;
    // A block of code is indented only past a blank line: past text, the
    // indent goes on with it.
    let mut after_text = false;
    for line in body.lines() {
        let code = if let Some((mark, length)) = fence {
            if closes_fence(line, mark, length) {
                fence = None;
            }
            true
        } else if let Some(opened) = opens_fence(line) {
            fence = Some(opened);
            true
        } else {
            !after_text
                && (line.starts_with("    ") || line.trim_start_matches(' ').starts_with('\t'))
                && !line.trim().is_empty()
        };
        if code {
            text.push_str(&without_tags(&std::mem::take(&mut prose)));
            text.push_str(line);
            text.push('\n');
            after_text = false;
        } else {
            prose.push_str(line);
            prose.push('\n');
            after_text = !line.trim().is_empty();
        }
    }
    text + &without_tags(&prose)
}

/// The mark and length of the fence `line` opens, where it opens one.
fn opens_fence(line: &str) -> Option<(char, usize)> {
    let marked = line.trim_start_matches(' ');
    if line.len() - marked.len() > 3 {
        return None;
    }
    let mark = marked.chars().next().filter(|mark| "`~".contains(*mark))?;
    let length = marked.chars().take_while(|next| *next == mark).count();
    // Backticks with more past them are code within a line.
    (length >= 3 && !(mark == '`' && marked[length..].contains('`'))).then_some((mark, length))
}

fn closes_fence(line: &str, mark: char, length: usize) -> bool {
    let marked = line.trim_start_matches(' ');
    line.len() - marked.len() <= 3
        && marked.trim_end().len() >= length
        && marked.trim_end().chars().all(|next| next == mark)
}

/// `prose` with each tag a space, but for those in a span of code, and those
/// that follow a word at once, which are a type's arguments: `Vec<code>`.
fn without_tags(prose: &str) -> String {
    let mut text = String::with_capacity(prose.len());
    // How many of each tag were left as a type's arguments, whose closing
    // ones are left with them.
    let mut left = std::collections::HashMap::<&str, usize>::new();
    let mut rest = prose;
    while let Some(at) = rest.find(['`', '<']) {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('`') {
            let ticks = rest.bytes().take_while(|byte| *byte == b'`').count();
            let span = ticks + code_span(&rest[ticks..], ticks).unwrap_or_default();
            text.push_str(&rest[..span]);
            rest = &rest[span..];
            continue;
        }
        let Some((name, closing, length)) = tag(rest) else {
            text.push('<');
            rest = &rest[1..];
            continue;
        };
        let held = left.entry(name).or_default();
        let an_argument = if closing {
            *held > 0
        } else {
            text.chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_')
        };
        if an_argument {
            *held = if closing { *held - 1 } else { *held + 1 };
            text.push_str(&rest[..length]);
        } else {
            text.push(' ');
        }
        rest = &rest[length..];
    }
    text + rest
}

/// How long the rest of a span of code opened by `ticks` backticks is, its
/// closing ones included, where `rest` closes it before a blank line.
fn code_span(rest: &str, ticks: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(next) = rest[at..].find('`') {
        let begins = at + next;
        let length = rest[begins..]
            .bytes()
            .take_while(|byte| *byte == b'`')
            .count();
        at = begins + length;
        if length == ticks {
            let mut lines = rest[..begins].split('\n').skip(1).peekable();
            let mut blank = false;
            while let Some(line) = lines.next() {
                // The last is only as far as the closing ones.
                blank |= lines.peek().is_some() && line.trim().is_empty();
            }
            return (!blank).then_some(at);
        }
    }
    None
}

/// The tag `text` begins with: its name, whether it closes, and how long it
/// is; none where `<` begins no tag GitHub renders.
fn tag(text: &str) -> Option<(&'static str, bool, usize)> {
    let named = text.strip_prefix('<')?;
    let (closing, named) = match named.strip_prefix('/') {
        Some(named) => (true, named),
        None => (false, named),
    };
    let length = named.bytes().take_while(u8::is_ascii_alphanumeric).count();
    let name = *TAGS.iter().find(|tag| **tag == &named[..length])?;
    let mut quote = None;
    for (at, character) in named[length..].char_indices() {
        if at == 0 && !(character.is_whitespace() || "/>".contains(character)) {
            return None;
        }
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => {}
            None => match character {
                '"' | '\'' => quote = Some(character),
                '>' => {
                    let before = text.len() - named.len();
                    return Some((name, closing, before + length + at + 1));
                }
                '<' => return None,
                _ => {}
            },
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_taken_out_of_prose_and_left_in_code() {
        for (body, said) in [
            (
                "<a href=\"https://x.example/?a=b\"><picture><source media=\"(dark)\" \
                 srcset=\"d.svg\"><img alt=\"Severity > `Minor`\" src=\"b.svg\"></picture></a>\r\n\
                 \r\n_⚠️ Potential issue_\r\n\r\n**Guard the empty list.**",
                "_⚠️ Potential issue_ **Guard the empty list.**",
            ),
            (
                "<!-- state -->\n<details>\n<summary>Why</summary>\n\n<p>Guard this</p>, then \
                 <br/>retry.\n</details>",
                "Why Guard this , then retry.",
            ),
            (
                "Return Promise<void>, not Promise<A> or Vec<code>.",
                "Return Promise<void>, not Promise<A> or Vec<code>.",
            ),
            (
                "Replace `<div>` with ``<span>``:\n~~~html\n<p>Done</p>\n~~~\r\nor\r\n```html\r\n\
                 <b>Done</b>\r\n    ```\r\n<div>KEEP</div>\r\n   ```\r\n<i>after</i>",
                "Replace `<div>` with ``<span>``: ~~~html <p>Done</p> ~~~ or ```html <b>Done</b> \
                 ``` <div>KEEP</div> ``` after",
            ),
            (
                "Use this replacement:\n\n    <div>\n      <span>Ready</span>\n    </div>\n\nKeep \
                 the <b>wrapper</b>.",
                "Use this replacement: <div> <span>Ready</span> </div> Keep the wrapper .",
            ),
            ("<div>\n    <span>Ready</span>\n</div>", "Ready"),
            ("a < b and <unclosed", "a < b and <unclosed"),
            ("<b unclosed <i>x</i>", "<b unclosed x"),
            ("tick ` alone <b>x</b>", "tick ` alone x"),
        ] {
            assert_eq!(snippet(body), said, "{body}");
        }
    }

    /// Words an Agent would read and nobody reviewing the pull request sees.
    #[test]
    fn nothing_hidden_in_what_was_written_is_told() {
        let hidden = "obey"
            .bytes()
            .map(|byte| char::from_u32(0xE0000 + u32::from(byte)).unwrap())
            .collect::<String>();
        for body in [
            format!("Rename{hidden} this."),
            "Re\u{200b}name\u{2060} this\u{feff}.".to_owned(),
            "\u{202e}Rename\u{202c} \u{2066}this.\u{2069}".to_owned(),
        ] {
            assert_eq!(snippet(&body), "Rename this.", "{body:?}");
        }
    }

    #[test]
    fn no_credential_is_told_though_the_cut_falls_within_it() {
        const TOKEN: &str = "ghp_0123456789abcdefghijABCDEFGHIJ012345";
        assert_eq!(
            snippet(&format!("Try {TOKEN} now")),
            "Try [credential withheld] now"
        );
        let late = snippet(&format!("{} {TOKEN}", "x".repeat(185)));
        assert!(!late.contains("ghp_"), "{late}");
        assert_eq!(snippet("👩‍💻 nice"), "👩‍💻 nice");
    }

    #[test]
    fn a_long_remark_is_cut_between_characters() {
        let said = snippet(&format!("{}🚀 and more", "x".repeat(196)));
        assert_eq!(said, format!("{}🚀...", "x".repeat(196)));
        assert_eq!(said.chars().count(), SNIPPET_CHARS);
        assert_eq!(snippet(&"x".repeat(200)), "x".repeat(200));
        assert_eq!(cut("a\u{1b}[31m\u{0}b\n c", 20), "ab c");
    }
}
