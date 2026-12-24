//! The names a Message gives the pictures it shows or mentions, found by
//! reading it as CommonMark (ADR-0086).
//!
//! Three things are a name: every image's destination, a reference-style one
//! included; a link's destination, whatever its label; and a code span's
//! text, with the white space at its ends taken off. An image's syntax is
//! itself the claim that its file is a picture, so every image is named; a
//! link or a code span claims it by its name alone, and is named only where
//! that ends in `.png`, `.jpg`, `.jpeg`, `.gif` or `.webp`, in any case.
//! Nothing in a fenced or an indented block of code is named, and neither is
//! a path written bare in prose. Whether a name is then read at all is
//! [`super::places`]'s to say.
//!
//! A name is what a Client matches an entry by, so it is the destination or
//! the text exactly as `pulldown-cmark` hands it over, under the options the
//! TUI reads a Message under.

use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};

use crate::protocol::PictureNaming;

/// The endings a link's or a code span's name is tried for.
const PICTURE_ENDINGS: [&str; 5] = [".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// One name a Message gives a picture, and how.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Named {
    pub(crate) name: String,
    pub(crate) named_as: PictureNaming,
}

/// The names `markdown` gives pictures, in the order they are taken: every
/// image first, in the order written, then the links and code spans, in the
/// order written. A name written more than one way is named once, as an
/// image where it is one and otherwise as it was first written.
pub(crate) fn names(markdown: &str) -> Vec<Named> {
    let mut images = Vec::new();
    let mut others = Vec::new();
    let mut in_code_block = false;
    for event in Parser::new_ext(markdown, shaman_text::message_markdown::options()) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            _ if in_code_block => {}
            Event::Start(Tag::Image { dest_url, .. }) => images.push(Named {
                name: dest_url.into_string(),
                named_as: PictureNaming::Image,
            }),
            // An email address in angle brackets is a link to write to,
            // and names no file.
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) if link_type != LinkType::Email && ends_as_a_picture(&dest_url) => {
                others.push(Named {
                    name: dest_url.into_string(),
                    named_as: PictureNaming::Link,
                });
            }
            Event::Code(text) if ends_as_a_picture(text.trim()) => others.push(Named {
                name: text.trim().to_owned(),
                named_as: PictureNaming::CodeSpan,
            }),
            _ => {}
        }
    }
    let mut seen = std::collections::HashSet::new();
    images
        .into_iter()
        .chain(others)
        .filter(|named| seen.insert(named.name.clone()))
        .collect()
}

/// Whether `name` ends as a picture's does, in any case.
fn ends_as_a_picture(name: &str) -> bool {
    PICTURE_ENDINGS.iter().any(|ending| {
        name.len() >= ending.len()
            && name.is_char_boundary(name.len() - ending.len())
            && name[name.len() - ending.len()..].eq_ignore_ascii_case(ending)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(markdown: &str) -> Vec<(String, PictureNaming)> {
        names(markdown)
            .into_iter()
            .map(|named| (named.name, named.named_as))
            .collect()
    }

    /// The one fixture of Markdown the Server and the desktop app's view
    /// read to the same names, and the names they read, in the order taken.
    #[test]
    fn the_fixture_reads_to_the_names_it_expects() {
        let directory = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/message_pictures"
        );
        let markdown = std::fs::read_to_string(format!("{directory}/spellings.md"))
            .expect("read the fixture of Markdown");
        let expected: Vec<serde_json::Value> = serde_json::from_str(
            &std::fs::read_to_string(format!("{directory}/spellings.names.json"))
                .expect("read the names it expects"),
        )
        .expect("the names it expects are JSON");
        let expected = expected
            .iter()
            .map(|entry| {
                (
                    entry["name"].as_str().expect("a name").to_owned(),
                    serde_json::from_value::<PictureNaming>(entry["named_as"].clone())
                        .expect("a way of naming"),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(named(&markdown), expected);
    }

    #[test]
    fn a_link_or_a_code_span_is_named_only_where_it_ends_as_a_picture_does() {
        assert_eq!(
            named("[a](docs/a.PNG) [b](docs/b.pdf) `c/c.JpEg` `d/d.txt` `e/e.webp ` [f](f/f.gif)"),
            [
                ("docs/a.PNG".to_owned(), PictureNaming::Link),
                ("c/c.JpEg".to_owned(), PictureNaming::CodeSpan),
                ("e/e.webp".to_owned(), PictureNaming::CodeSpan),
                ("f/f.gif".to_owned(), PictureNaming::Link),
            ]
        );
    }

    #[test]
    fn an_email_address_in_angle_brackets_names_no_file() {
        assert_eq!(
            named("<docs/a@b.png> <file:///tmp/c.png>"),
            [("file:///tmp/c.png".to_owned(), PictureNaming::Link)]
        );
    }

    #[test]
    fn every_image_is_named_whatever_its_name_ends_in() {
        assert_eq!(
            named("![a](docs/chart) ![b](https://example.com/b.svg)"),
            [
                ("docs/chart".to_owned(), PictureNaming::Image),
                ("https://example.com/b.svg".to_owned(), PictureNaming::Image),
            ]
        );
    }

    #[test]
    fn images_are_taken_before_the_links_and_code_spans_written_ahead_of_them() {
        assert_eq!(
            named("`one/a.png` then [two](two/b.png) then ![three](three/c.png)"),
            [
                ("three/c.png".to_owned(), PictureNaming::Image),
                ("one/a.png".to_owned(), PictureNaming::CodeSpan),
                ("two/b.png".to_owned(), PictureNaming::Link),
            ]
        );
    }

    #[test]
    fn nothing_in_a_block_of_code_or_bare_in_prose_is_named() {
        let markdown = "See docs/a.png here.\n\n```\n![x](fenced/x.png)\n`fenced/y.png`\n```\n\n    ![z](indented/z.png)\n";
        assert_eq!(named(markdown), []);
    }

    #[test]
    fn a_name_that_ends_in_a_character_past_one_byte_is_no_picture() {
        assert!(!ends_as_a_picture("é"));
        assert!(!ends_as_a_picture("a.pngé"));
        assert!(ends_as_a_picture("é.png"));
    }
}
