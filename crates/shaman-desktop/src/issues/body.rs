//! An issue's words, or a comment's, drawn: Markdown anyone at all may have written.
//!
//! - It loads nothing. An image is asked of the Forge's own media through the Server that reaches it
//!   ([`crate::forge_media`]) and drawn from what that answers, or stands as its name; no address in a body is ever
//!   fetched by the window.
//! - It opens nothing but a web page, and only where pressed.
//! - It hides nothing: no character its reader cannot see, or that turns the text around it about, is drawn.
//! - Raw HTML draws as its words alone, but for an `<img>`, which is how GitHub writes an image pasted at a size.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::rc::Rc;

use pulldown_cmark::{Event, Parser, Tag};
use rune::{El, IntersectionSpec, Tx, col, memo};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, Markdown, MarkdownStyle};
use shaman_client_model::forge_media::ForgeMedia;
use shaman_client_model::issues::{IssueAt, plain};
use shaman_protocol::IssueTrackerKind;

use super::parts;
use crate::forge_media;
use crate::pictures::markdown::{MARKDOWN_OPTIONS, drawn_images, framed_images};
use crate::window::Window;

/// How far past the window's edge an image is already fetched for, in points.
const NEAR: f32 = 400.0;

/// How many bodies are kept ready to draw again: more than a window shows of any thread, and few enough that a long
/// one leaves little behind.
const BODIES_KEPT: usize = 128;

/// A body made ready to draw.
pub(crate) struct Readable {
    /// Its Markdown, with nothing in it a reader cannot see and no HTML.
    pub(crate) markdown: String,
    /// The images it draws, in order: each one's address and what its author called it.
    pub(crate) images: Vec<(String, String)>,
    /// Names `markdown` apart from any other, for a drawing kept against it.
    revision: u64,
}

impl Readable {
    pub(crate) fn of(source: &str) -> Readable {
        // A tab keeps its width, which the model's cleaning of a line makes one space.
        let cleaned = plain::drawn_lines(&source.replace('\t', "    "));
        // A reference is read before the HTML around it, and again for what that HTML's attributes held.
        let markdown =
            without_hidden_references(&without_html(&without_hidden_references(&cleaned)));
        let mut hasher = std::hash::DefaultHasher::new();
        markdown.hash(&mut hasher);
        Readable {
            images: drawn_images(&markdown),
            revision: hasher.finish(),
            markdown,
        }
    }
}

/// The bodies last drawn, made ready to draw, those longest since drawn let go of past [`BODIES_KEPT`].
#[derive(Default)]
pub(crate) struct Bodies {
    drawn: u64,
    held: HashMap<String, (u64, Rc<Readable>)>,
}

impl Bodies {
    pub(crate) fn of(&mut self, source: &str) -> Rc<Readable> {
        self.drawn += 1;
        if let Some((drawn, readable)) = self.held.get_mut(source) {
            *drawn = self.drawn;
            return readable.clone();
        }
        while self.held.len() >= BODIES_KEPT {
            let Some(oldest) = self
                .held
                .iter()
                .min_by_key(|(_, (drawn, _))| *drawn)
                .map(|(source, _)| source.clone())
            else {
                break;
            };
            self.held.remove(&oldest);
        }
        let readable = Rc::new(Readable::of(source));
        self.held
            .insert(source.to_owned(), (self.drawn, readable.clone()));
        readable
    }

    pub(crate) fn clear(&mut self) {
        self.held.clear();
    }
}

/// `source` without the character references (`&#x202E;`, `&zwj;`) that stand for something no reader sees, or that
/// turns the text around it about: Markdown reads them as that character once the source is already clean. Code reads
/// none, and keeps its own.
fn without_hidden_references(source: &str) -> String {
    let mut source = source.to_owned();
    // One taken out may leave another behind, its halves now side by side.
    while let Some(cleaned) = without_references_read(&source) {
        source = cleaned;
    }
    source
}

/// `source` with each such reference it holds taken out once, or nothing where it holds none.
fn without_references_read(source: &str) -> Option<String> {
    if !source.contains('&') {
        return None;
    }
    let mut code: Vec<Range<usize>> = Vec::new();
    for (event, range) in Parser::new_ext(source, MARKDOWN_OPTIONS).into_offset_iter() {
        if matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))) {
            code.push(range);
        }
    }
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    let mut code = code.into_iter().peekable();
    for (start, _) in source.match_indices('&') {
        while code.next_if(|range| range.end <= start).is_some() {}
        if code.peek().is_some_and(|range| range.contains(&start)) {
            continue;
        }
        // The longest name HTML has for a character is 33 letters.
        let Some(end) = source[start..]
            .bytes()
            .take(40)
            .position(|byte| byte == b';')
            .map(|length| start + length + 1)
        else {
            continue;
        };
        let reference = &source[start..end];
        if !hides(reference) {
            continue;
        }
        out.push_str(&source[at..start]);
        at = end;
    }
    (at > 0).then(|| {
        out.push_str(&source[at..]);
        out
    })
}

/// Whether `reference` is one Markdown reads as something nothing is drawn for.
fn hides(reference: &str) -> bool {
    let inside = &reference[1..reference.len() - 1];
    if !inside
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'#')
    {
        return false;
    }
    // A joiner alone is drawn as nothing, so one written by reference is taken out with the rest: an emoji's parts are
    // joined by the character itself.
    let read = Parser::new(reference)
        .filter_map(|event| match event {
            Event::Text(text) => Some(text.into_string()),
            _ => None,
        })
        .collect::<String>();
    read != reference && plain::drawn(&read).is_empty()
}

/// `source` with each run of HTML in it replaced by what it says.
fn without_html(source: &str) -> String {
    if !source.contains('<') {
        return source.to_owned();
    }
    let mut spans: Vec<(Range<usize>, bool)> = Vec::new();
    for (event, range) in Parser::new_ext(source, MARKDOWN_OPTIONS).into_offset_iter() {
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

/// What a body is drawn in, held once for every one of a thread.
pub(crate) struct Drawing {
    pub(crate) kit: Kit,
    pub(crate) markdown: MarkdownStyle,
    pub(crate) syntax: SyntaxTheme,
    /// Names the styles above, so a body kept drawn is drawn again in others.
    pub(crate) version: u64,
    /// The widest an image in one is drawn.
    pub(crate) width: f32,
}

/// Where in an issue a body is said: in its own description, or in the comment named.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Said {
    Issue,
    Comment(String),
}

/// Element key of the image at `place` of the body keyed `key`.
pub(crate) fn image_key(key: &str, place: usize) -> String {
    format!("{key}-image-{place}")
}

/// `readable`'s image at `place`, as the Server reaching issue `at` is asked for it, where it is one any page may show.
pub(crate) fn media_of(at: &IssueAt, readable: &Readable, place: usize) -> Option<ForgeMedia> {
    let (src, _) = readable.images.get(place)?;
    plain::web_url(src)?;
    Some(ForgeMedia {
        origin: at.origin.clone(),
        url: src.clone(),
        repo: (at.issue.tracker == IssueTrackerKind::GitHub).then(|| at.issue.scope.clone()),
    })
}

/// `source`, which issue `at` says where `said` is, drawn under `key`: kept as it was drawn until the issue, what it
/// says, what it is drawn in or how one of its images stands is another.
pub(crate) fn view(
    window: &Window,
    at: &IssueAt,
    said: &Said,
    source: &str,
    key: &str,
    drawing: &Drawing,
) -> El {
    let readable = window.issues.bodies.borrow_mut().of(source);
    let images = (0..readable.images.len())
        .map(|place| {
            media_of(at, &readable, place).map(|media| forge_media::standing(window, &media))
        })
        .collect::<Vec<_>>();
    let copied = window.markdown_copy.active_in(key);
    let mermaid_scope = crate::mermaid::issue_scope(at, key);
    let mermaid_digest = window.mermaid.scope_digest(&mermaid_scope);
    memo(
        key,
        (
            // What is drawn acts on the issue it is of, and two may say the very same.
            at,
            readable.revision,
            drawing.version,
            drawing.width.to_bits(),
            images,
            copied,
            mermaid_digest,
        ),
        || built(window, at, said, &readable, key, &mermaid_scope, drawing),
    )
}

fn built(
    window: &Window,
    at: &IssueAt,
    said: &Said,
    readable: &Readable,
    key: &str,
    mermaid_scope: &str,
    drawing: &Drawing,
) -> El {
    let kit = &drawing.kit;
    let mut markdown = Markdown::new(readable.markdown.as_str())
        .style(drawing.markdown.clone())
        .selectable(true)
        .copy_source(window.copies_markdown_selection())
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
    markdown = crate::mermaid::apply(
        markdown,
        readable.markdown.as_str(),
        crate::mermaid::MermaidContext {
            scope: mermaid_scope.to_owned(),
            key_prefix: key,
            index_offset: 0,
            streaming: false,
            transcript_focus: None,
            markdown_style: &drawing.markdown,
            syntax: &drawing.syntax,
            copy_frames: Some(crate::markdown_copy::CopyFrames {
                memo_key: key,
                owner: key,
                active: window.markdown_copy.active_for_owner(key),
                focusable: true,
                style_version: drawing.version,
                kit,
            }),
            kit,
        },
        window,
    );
    if !readable.images.is_empty() {
        let drawn = readable
            .images
            .iter()
            .enumerate()
            .map(|(place, (_, alt))| {
                Some(image_of(
                    window, at, said, readable, place, alt, key, drawing,
                ))
            })
            .collect::<Vec<Option<El>>>();
        let drawn = RefCell::new(drawn);
        markdown = framed_images(
            markdown,
            window.pictures.sentinel(),
            |_| Some(None),
            move |shown, place, _| {
                drawn
                    .borrow_mut()
                    .get_mut(place)
                    .and_then(Option::take)
                    .unwrap_or(shown)
            },
        );
    }
    col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .child(markdown.build(kit))
}

/// One image of a body: what the Forge's media store has of it, which is told as it nears view and as it leaves.
#[allow(
    clippy::too_many_arguments,
    reason = "which image it is and what it is drawn in"
)]
fn image_of(
    window: &Window,
    at: &IssueAt,
    said: &Said,
    readable: &Readable,
    place: usize,
    alt: &str,
    key: &str,
    drawing: &Drawing,
) -> El {
    let kit = &drawing.kit;
    let called = plain::one_line(alt);
    let key = image_key(key, place);
    let Some(media) = media_of(at, readable, place) else {
        // What no page could show names itself, and is asked of nobody.
        let named = ForgeMedia {
            origin: at.origin.clone(),
            url: readable.images[place].0.clone(),
            repo: None,
        };
        return parts::quiet(plain::one_line(&named.name(&called)), kit).key(key);
    };
    let seen = (key.clone(), at.clone(), said.clone());
    col()
        .key(format!("{key}-place"))
        .min_w(0.0)
        .items_start()
        .on_intersection(
            IntersectionSpec::new().root_margin_all(NEAR),
            move |window: &mut Window, entry, _| {
                let (key, at, said) = seen.clone();
                window.issue_image_seen(key, (at, said, place), entry.is_intersecting);
            },
        )
        .child(forge_media::image(
            window,
            &media,
            &called,
            key,
            drawing.width,
            kit,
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

    /// What `source` says once Markdown has read it, as a reader is shown it.
    fn read(source: &str) -> String {
        let readable = Readable::of(source);
        Parser::new_ext(&readable.markdown, MARKDOWN_OPTIONS)
            .filter_map(|event| match event {
                Event::Text(text) | Event::Code(text) => Some(text.into_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_hidden_character_written_by_reference_is_drawn_no_more_than_one_written_as_itself() {
        for hidden in [
            "&#x202E;",
            "&#8238;",
            "&#x200B;",
            "&ZeroWidthSpace;",
            "&zwj;",
            "&rlm;",
            "&shy;",
            "&#xE0041;",
            "&#x1b;",
            "&#X0202e;",
            "&#x20&#x200B;2E;",
            "&#x2&shy;02&zwj;E;",
        ] {
            for (source, said) in [
                (format!("pay {hidden}evil"), "pay evil"),
                (
                    format!("**pay** [{hidden}evil](https://a.test)"),
                    "pay evil",
                ),
                (format!("<b>pay {hidden}evil</b>"), "pay evil"),
                (format!("<div>pay {hidden}evil</div>"), "pay evil"),
                (
                    format!("![pay {hidden}evil](https://a.test/b.png)"),
                    "pay evil",
                ),
                (
                    format!("<img src=\"https://a.test/b.png\" alt=\"pay {hidden}evil\">"),
                    "pay evil",
                ),
            ] {
                assert_eq!(read(&source).trim(), said, "{source}");
            }
            // Code shows a reference as it is written, and reads none.
            assert_eq!(read(&format!("`a{hidden}b`")), format!("a{hidden}b"));
        }
        assert_eq!(
            read("a &amp; b &lt; c &copy; &eacute; &nosuch; &#x1F680;"),
            "a & b < c © é &nosuch; 🚀"
        );
        let alt = Readable::of("<img alt=\"a&amp;#x202E;b\" src=\"https://a.test/b.png\">");
        assert_eq!(alt.images[0].1, "ab", "whatever it was wrapped in");
    }

    #[test]
    fn only_so_many_bodies_are_kept_those_last_drawn_among_them() {
        let mut bodies = Bodies::default();
        let first = bodies.of("first");
        for at in 0..BODIES_KEPT * 2 {
            bodies.of(&format!("body {at}"));
            assert!(Rc::ptr_eq(&bodies.of("first"), &first));
        }
        assert_eq!(bodies.held.len(), BODIES_KEPT);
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
