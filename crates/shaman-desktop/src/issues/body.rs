//! An issue's words, or a comment's, drawn: Markdown anyone at all may have written.
//!
//! - It loads nothing. An image is asked of the Forge's own media through the Server that reaches it
//!   ([`crate::forge_media`]) and drawn from what that answers, or stands as its name; no address in a body is ever
//!   fetched by the window.
//! - It opens nothing but a web page, and only where pressed.
//! - It hides nothing: no character its reader cannot see, or that turns the text around it about, is drawn.
//! - Raw HTML draws as its words alone, but for an `<img>`, which is how GitHub writes an image pasted at a size.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use pulldown_cmark::{Event, Options, Parser, Tag};
use rune::{El, IntersectionSpec, Tx, col};
use rune_kit::Markdown;
use shaman_client_model::forge_media::ForgeMedia;
use shaman_client_model::issues::{IssueAt, plain};
use shaman_protocol::IssueTrackerKind;

use super::parts;
use crate::forge_media;
use crate::pictures::markdown::drawn_images;
use crate::theme::Styles;
use crate::window::Window;

/// How far past the window's edge an image is already fetched for, in points.
const NEAR: f32 = 400.0;

/// A body made ready to draw.
pub(crate) struct Readable {
    /// Its Markdown, with nothing in it a reader cannot see and no HTML.
    pub(crate) markdown: String,
    /// The images it draws, in order: each one's address and what its author called it.
    pub(crate) images: Vec<(String, String)>,
}

impl Readable {
    pub(crate) fn of(source: &str) -> Readable {
        // A tab keeps its width, which the model's cleaning of a line makes one space.
        let markdown = without_html(&plain::drawn_lines(&source.replace('\t', "    ")));
        Readable {
            images: drawn_images(&markdown),
            markdown,
        }
    }
}

/// `source` with each run of HTML in it replaced by what it says.
fn without_html(source: &str) -> String {
    if !source.contains('<') {
        return source.to_owned();
    }
    let mut spans: Vec<(Range<usize>, bool)> = Vec::new();
    for (event, range) in Parser::new_ext(source, Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Start(Tag::HtmlBlock) => spans.push((range, true)),
            // Within a block already taken whole, or on its own in a line.
            Event::InlineHtml(_)
                if spans
                    .last()
                    .is_none_or(|(taken, _)| range.start >= taken.end) =>
            {
                spans.push((range, false));
            }
            _ => {}
        }
    }
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    for (range, block) in spans {
        out.push_str(&source[at..range.start]);
        out.push_str(&said_by_html(&source[range.clone()], block));
        at = range.end;
    }
    out.push_str(&source[at..]);
    out
}

/// What `html` says: its text, and its images as Markdown's.
fn said_by_html(html: &str, block: bool) -> String {
    let mut said = String::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        said.push_str(&escaped(&rest[..at]));
        rest = &rest[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            rest = comment
                .find("-->")
                .map_or("", |end| &comment[end + "-->".len()..]);
            continue;
        }
        let Some(end) = tag_end(rest) else {
            break;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let name = tag
            .trim_start_matches('/')
            .split(|character: char| !character.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        match name.as_str() {
            "img" => said.push_str(&image(tag)),
            "br" => said.push_str("  \n"),
            // What a fold is called parts from what it holds.
            "summary" | "p" | "div" | "li" | "tr" if tag.starts_with('/') && block => {
                said.push_str("\n\n");
            }
            _ => {}
        }
    }
    if !rest.starts_with('<') {
        said.push_str(&escaped(rest));
    }
    if block {
        said.push('\n');
    }
    said
}

/// Where the tag `html` begins with ends, no `>` within a quoted value being its end.
fn tag_end(html: &str) -> Option<usize> {
    let mut quoted = None;
    for (at, character) in html.char_indices() {
        match (quoted, character) {
            (Some(quote), _) if quote == character => quoted = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quoted = Some(character),
            (None, '>') => return Some(at),
            (None, _) => {}
        }
    }
    None
}

/// The image the `<img>` whose inside is `tag` shows, as Markdown writes one, where its address is one a page may have.
fn image(tag: &str) -> String {
    let called = attribute(tag, "alt").unwrap_or_default();
    let called = plain::one_line(&called.replace(['[', ']', '\\', '!'], " "));
    let address = attribute(tag, "src").unwrap_or_default();
    match plain::web_url(&address).filter(|url| !url.contains(['<', '>', '\\'])) {
        Some(url) => format!("![{called}](<{url}>)"),
        None => escaped(&called),
    }
}

/// The value the tag `tag` gives `name`.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag.split_once(char::is_whitespace)?.1;
    loop {
        rest = rest
            .trim_start_matches(|character: char| character.is_whitespace() || character == '/');
        if rest.is_empty() {
            return None;
        }
        let end = rest
            .find(|character: char| character.is_whitespace() || character == '=')
            .unwrap_or(rest.len());
        let (named, after) = rest.split_at(end);
        let after = after.trim_start();
        let Some(value) = after.strip_prefix('=').map(str::trim_start) else {
            // One with no value; an empty name would go round for ever.
            rest = if named.is_empty() {
                after.get(1..).unwrap_or_default()
            } else {
                after
            };
            continue;
        };
        let (value, after) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => value[1..].split_once(quote)?,
            _ => value
                .find(char::is_whitespace)
                .map_or((value, ""), |end| value.split_at(end)),
        };
        if named.eq_ignore_ascii_case(name) {
            return Some(unescaped(value));
        }
        rest = after;
    }
}

fn unescaped(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// `words` as Markdown saying them and nothing else.
fn escaped(words: &str) -> String {
    let mut escaped = String::with_capacity(words.len());
    for character in words.chars() {
        if matches!(
            character,
            '\\' | '`' | '*' | '_' | '[' | ']' | '#' | '!' | '|' | '~' | '<' | '>'
        ) {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// `source`, which issue `at` or one of its comments says, drawn under `key` no wider than `width`.
pub(crate) fn view(
    window: &Window,
    at: &IssueAt,
    source: &str,
    key: &str,
    width: f32,
    styles: &Styles,
) -> El {
    let readable = window
        .issues
        .bodies
        .borrow_mut()
        .entry(source.to_owned())
        .or_insert_with(|| Rc::new(Readable::of(source)))
        .clone();
    let kit = &styles.kit;
    let mut markdown = Markdown::new(readable.markdown.clone())
        .style(styles.markdown.clone())
        .selectable(true)
        .wrap_anywhere(true)
        .on_link_tx(|window: &mut Window, url: &str, tx: &mut Tx| {
            if let Some(url) = plain::web_url(url) {
                window.services.links.open(tx, url);
            }
        })
        .on_link_secondary(|window: &mut Window, url: &str, press, tx: &mut Tx| {
            let link = plain::web_url(url).map(str::to_owned);
            window.offer_copy(press, link, tx);
        });
    if !readable.images.is_empty() {
        let drawn = readable
            .images
            .iter()
            .enumerate()
            .map(|(place, (src, alt))| {
                Some(image_of(
                    window,
                    at,
                    src,
                    alt,
                    format!("{key}-image-{place}"),
                    width,
                    styles,
                ))
            })
            .collect::<Vec<Option<El>>>();
        // Rune draws what `image_frame` returns in an image's place, in order, where `images` has a picture for it
        // that is ready: one blank pixel is, as a Transcript's pictures have it (`crate::pictures::markdown`).
        let blank = window.pictures.sentinel();
        let drawn = RefCell::new((0, drawn));
        markdown = markdown
            .images(move |_| Some(blank.clone()))
            .image_frame(move |_, _| {
                let (place, drawn) = &mut *drawn.borrow_mut();
                let image = drawn.get_mut(*place).and_then(Option::take);
                *place += 1;
                col().w_full().min_w(0.0).items_start().children(image)
            });
    }
    col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .child(markdown.build(kit))
}

/// One image of a body: what the Forge's media store has of it, which is told as it nears view and as it leaves.
fn image_of(
    window: &Window,
    at: &IssueAt,
    src: &str,
    alt: &str,
    key: String,
    width: f32,
    styles: &Styles,
) -> El {
    let called = plain::one_line(alt);
    let media = ForgeMedia {
        origin: at.origin.clone(),
        url: src.to_owned(),
        repo: (at.issue.tracker == IssueTrackerKind::GitHub).then(|| at.issue.scope.clone()),
    };
    // What no page could show names itself, and is asked of nobody.
    if plain::web_url(src).is_none() {
        return parts::quiet(plain::one_line(&media.name(&called)), &styles.kit).key(key);
    }
    let seen = (key.clone(), at.clone(), media.clone());
    col()
        .key(format!("{key}-place"))
        .min_w(0.0)
        .items_start()
        .on_intersection(
            IntersectionSpec::new().root_margin_all(NEAR),
            move |window: &mut Window, entry, _| {
                let (key, at, media) = seen.clone();
                window.issue_image_seen(key, at, media, entry.is_intersecting);
            },
        )
        .child(forge_media::image(
            window,
            &media,
            &called,
            key,
            width,
            &styles.kit,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_says_its_words_and_its_images_and_nothing_else() {
        let readable = Readable::of(
            "Before <kbd>Esc</kbd> <!-- hidden --> after\n\n<details>\n<summary>The *log*</summary>\n\nInside\n\n\
             </details>\n\n<img width=\"600\" alt=\"The [menu]\" src=\"https://github.com/user-attachments/assets/1?a=1&amp;b=2\">\n\n\
             <script src=\"https://evil.test/a.js\">go()</script>\n",
        );
        assert!(
            readable.markdown.starts_with("Before Esc  after"),
            "{}",
            readable.markdown
        );
        assert!(
            readable.markdown.contains("The \\*log\\*"),
            "{}",
            readable.markdown
        );
        assert!(readable.markdown.contains("Inside"));
        assert!(!readable.markdown.contains("hidden") && !readable.markdown.contains("evil"));
        assert_eq!(
            readable.images,
            [(
                "https://github.com/user-attachments/assets/1?a=1&b=2".to_owned(),
                "The menu".to_owned()
            )]
        );
    }

    #[test]
    fn an_image_of_html_is_one_only_at_a_web_address() {
        for address in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:image/png;base64,AA",
        ] {
            let readable = Readable::of(&format!("<img alt=\"x\" src='{address}'>"));
            assert!(readable.images.is_empty(), "{address}");
        }
    }

    #[test]
    fn a_body_keeps_its_code_and_draws_nothing_unseen() {
        let readable =
            Readable::of("```html\n<img src=\"x\">\n\tindented\n```\na\u{200b}b\u{202e}c");
        assert!(readable.markdown.contains("<img src=\"x\">\n    indented"));
        assert!(readable.markdown.ends_with("abc"));
        assert!(readable.images.is_empty());
    }

    #[test]
    fn a_tag_left_open_or_empty_ends() {
        for html in [
            "<img",
            "<img =",
            "<img = >",
            "<img src= >",
            "<img ''>",
            "< >",
            "<!-- never ended",
        ] {
            let _ = Readable::of(html);
            let _ = said_by_html(html, true);
        }
    }
}
