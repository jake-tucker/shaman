//! Practical Markdown projection for Agent-authored transcript content.
//!
//! Footnotes and a small safe HTML subset are projected deliberately. The
//! Markdown math, definition-list, superscript and subscript extensions remain
//! disabled; raw HTML super/subscript tags therefore keep only their text.

use std::collections::{HashMap, HashSet, VecDeque};

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};

use crate::theme::Theme;

use super::text_layout::{StyledLayout, StyledLine, StyledSpan};

pub(super) mod copy;
mod html;
mod mermaid;
mod syntax;

pub(super) use shaman_text::message_markdown::options;

/// One rendered or source-toggled Mermaid diagram header and vertical extent
/// emitted for a Markdown render: `line` is the clickable header line, and
/// `line..end_line` covers the diagram's full height (header through last body
/// line) for viewport-scoped keyboard toggling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DiagramToggleLine {
    /// Line index of the interactive header line in `RenderedMarkdown::lines`.
    pub(super) line: usize,
    /// Exclusive line index just past the diagram's last body line.
    pub(super) end_line: usize,
    /// 0-based Mermaid fence ordinal within the Markdown document.
    pub(super) index: usize,
}

/// Projected Markdown lines alongside any interactive Mermaid source toggle
/// header lines emitted for this render.
pub(super) struct RenderedMarkdown {
    pub(super) lines: Vec<StyledLine>,
    pub(super) diagram_toggles: Vec<DiagramToggleLine>,
    /// Next 0-based Mermaid fence ordinal after this render (for multi-segment
    /// Agent Messages that interleave HTML visuals and Mermaid diagrams).
    pub(super) mermaid_end: usize,
}

#[cfg(test)]
pub(super) fn render(content: &str, theme: &Theme, width: u16) -> Vec<StyledLine> {
    render_with_hyperlinks(content, theme, width, false)
}

#[cfg(test)]
pub(super) fn render_with_hyperlinks(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
) -> Vec<StyledLine> {
    render_with_diagrams(content, theme, width, hyperlinks, None).lines
}

pub(super) fn render_with_diagrams(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
    show_source: Option<&HashSet<usize>>,
) -> RenderedMarkdown {
    render_with_diagrams_offset(content, theme, width, hyperlinks, show_source, 0)
}

pub(super) fn render_with_diagrams_offset(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
    show_source: Option<&HashSet<usize>>,
    mermaid_offset: usize,
) -> RenderedMarkdown {
    render_prose(
        content,
        theme,
        false,
        width,
        hyperlinks,
        show_source,
        mermaid_offset,
    )
}

/// External Markdown (issues, release notes): a link is followed only to a
/// web page, and an image is a link to one — `[image: alt ↗]`, by its file's
/// name where it has no words of its own — since these views scroll and draw
/// no picture. Nothing of it is drawn for a copy to read.
pub(super) fn render_web_markdown(content: &str, theme: &Theme, width: u16) -> Vec<StyledLine> {
    render_issue_with_diagrams(content, theme, width, None).lines
}

pub(super) fn render_issue_with_diagrams(
    content: &str,
    theme: &Theme,
    width: u16,
    show_source: Option<&HashSet<usize>>,
) -> RenderedMarkdown {
    let (list_plans, code_block_closed) = block_plans(content);
    let events = html::normalize(Parser::new_ext(content, options()));
    let footnotes = footnote_numbers(&events);
    let mut renderer = Renderer::new(
        theme,
        false,
        width,
        true,
        list_plans,
        code_block_closed,
        footnotes,
        show_source,
        0,
    );
    renderer.image_links = true;
    for event in events {
        renderer.event(event);
    }
    let mut rendered = renderer.finish();
    for span in rendered.lines.iter_mut().flat_map(|line| &mut line.spans) {
        span.target = span
            .target
            .take()
            .filter(|target| shaman_client_model::issues::plain::web_url(target).is_some());
    }
    rendered
}

#[cfg(test)]
pub(super) fn render_reasoning(content: &str, theme: &Theme, width: u16) -> Vec<StyledLine> {
    render_reasoning_with_hyperlinks(content, theme, width, false)
}

#[cfg(test)]
pub(super) fn render_reasoning_with_hyperlinks(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
) -> Vec<StyledLine> {
    render_reasoning_with_diagrams(content, theme, width, hyperlinks, None).lines
}

pub(super) fn render_reasoning_with_diagrams(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
    show_source: Option<&HashSet<usize>>,
) -> RenderedMarkdown {
    render_prose(content, theme, true, width, hyperlinks, show_source, 0)
}

/// How many lines [`render_reasoning_with_diagrams`] projects for the same
/// arguments, for a Fold that shows only that count. It drives the very
/// renderer the projection does, so the count cannot drift from the lines a
/// Fold opens onto — a table still wraps its cells to `width`, and a link's
/// destination is still printed or not as `hyperlinks` says — but it builds no
/// copy Document for those lines to carry. That Document is the second copy of
/// every word a projection holds, and nothing a count is wanted for reads it.
#[cfg(test)]
pub(super) fn reasoning_line_count(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
) -> usize {
    reasoning_line_count_with_diagrams(content, theme, width, hyperlinks, None)
}

pub(super) fn reasoning_line_count_with_diagrams(
    content: &str,
    theme: &Theme,
    width: u16,
    hyperlinks: bool,
    show_source: Option<&HashSet<usize>>,
) -> usize {
    paint(
        content,
        theme,
        true,
        width,
        hyperlinks,
        false,
        show_source,
        0,
    )
    .0
    .lines
    .len()
}

fn render_prose(
    content: &str,
    theme: &Theme,
    subdued: bool,
    width: u16,
    hyperlinks: bool,
    show_source: Option<&HashSet<usize>>,
    mermaid_offset: usize,
) -> RenderedMarkdown {
    let (mut rendered, document) = paint(
        content,
        theme,
        subdued,
        width,
        hyperlinks,
        true,
        show_source,
        mermaid_offset,
    );
    if let Some(document) = document.map(std::sync::Arc::new) {
        for line in &mut rendered.lines {
            line.markdown = Some(document.clone());
        }
    }
    rendered
}

/// Paints `content` into lines, and builds the copy Document beside them when
/// `copy` asks for one. Whether it does changes only the source ranges the
/// painted spans carry, never which lines are painted or what they read.
#[allow(clippy::too_many_arguments)]
fn paint(
    content: &str,
    theme: &Theme,
    subdued: bool,
    width: u16,
    hyperlinks: bool,
    copy: bool,
    show_source: Option<&HashSet<usize>>,
    mermaid_offset: usize,
) -> (RenderedMarkdown, Option<copy::Document>) {
    let (list_plans, code_block_closed) = block_plans(content);
    let parser = Parser::new_ext(content, options());
    // Markdown can split a single identifier at underscores and brackets.
    // Merge before painting so both the text and its copy ranges stay whole.
    let events = if content.contains(shaman_client_model::model_mention::PREFIX) {
        html::normalize(pulldown_cmark::TextMergeStream::new(parser))
    } else {
        html::normalize(parser)
    };
    let footnotes = footnote_numbers(&events);
    #[cfg(test)]
    if copy {
        tests::count_copy_document();
    }
    let mut builder = copy.then(|| copy::Builder::new(list_plans.clone(), footnotes.clone()));
    let mut renderer = Renderer::new(
        theme,
        subdued,
        width,
        hyperlinks,
        list_plans,
        code_block_closed,
        footnotes,
        show_source,
        mermaid_offset,
    );
    for event in events {
        if let Some(builder) = &mut builder {
            renderer.source = builder.event(&event, renderer.content_width());
        }
        renderer.event(event);
    }
    (renderer.finish(), builder.map(copy::Builder::finish))
}

/// What an image with no words of its own is called: its file's name, or an
/// untitled one where its address has none.
fn image_name(destination: &str) -> String {
    destination
        .split(['?', '#'])
        .next()
        .and_then(|path| {
            path.split_once("://")
                .map_or(path, |(_, rest)| rest)
                .split_once('/')
        })
        .and_then(|(_, path)| path.rsplit('/').find(|part| !part.is_empty()))
        .map(shaman_client_model::issues::plain::one_line)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "untitled".to_owned())
}

fn footnote_numbers(events: &[Event<'_>]) -> HashMap<String, usize> {
    let mut numbers = HashMap::new();
    for event in events {
        if let Event::Start(Tag::FootnoteDefinition(label)) = event {
            let next = numbers.len() + 1;
            numbers.entry(label.to_string()).or_insert(next);
        }
    }
    for event in events {
        if let Event::FootnoteReference(label) = event {
            let next = numbers.len() + 1;
            numbers.entry(label.to_string()).or_insert(next);
        }
    }
    numbers
}

fn footnote_number(numbers: &HashMap<String, usize>, label: &str) -> usize {
    numbers.get(label).copied().unwrap_or(1)
}

#[derive(Clone, Copy)]
struct ListPlan {
    marker_width: usize,
    delimiter: char,
    loose: bool,
}

/// Pulldown reports an ordered list's starting number, but not its delimiter
/// or widest marker, nor whether a fenced code block has a closing fence yet.
/// Its source ranges retain those facts in one pass before paint begins.
fn block_plans(content: &str) -> (VecDeque<ListPlan>, VecDeque<bool>) {
    let mut plans = Vec::new();
    let mut code_block_closed = VecDeque::new();
    let mut active = Vec::new();
    let mut depth = 0_usize;
    for (event, range) in Parser::new_ext(content, options()).into_offset_iter() {
        match event {
            Event::Start(Tag::List(first)) => {
                let delimiter = first
                    .and_then(|_| {
                        content[range]
                            .bytes()
                            .find(|byte| !byte.is_ascii_digit())
                            .map(char::from)
                    })
                    .filter(|delimiter| matches!(delimiter, '.' | ')'))
                    .unwrap_or('.');
                let index = plans.len();
                plans.push(ListPlan {
                    marker_width: 2,
                    delimiter,
                    loose: false,
                });
                active.push((index, first, 0_u64, None));
                depth = depth.saturating_add(1);
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let closed = matches!(kind, CodeBlockKind::Fenced(_))
                    && is_fenced_code_block_closed(&content[range]);
                code_block_closed.push_back(closed);
                depth = depth.saturating_add(1);
            }
            Event::Start(Tag::Item) => {
                if let Some((_, _, count, item_content_depth)) = active.last_mut() {
                    *count = count.saturating_add(1);
                    *item_content_depth = Some(depth.saturating_add(1));
                }
                depth = depth.saturating_add(1);
            }
            Event::Start(Tag::Paragraph) => {
                if let Some((index, _, _, Some(item_content_depth))) = active.last()
                    && *item_content_depth == depth
                {
                    plans[*index].loose = true;
                }
                depth = depth.saturating_add(1);
            }
            Event::End(TagEnd::List(_)) => {
                depth = depth.saturating_sub(1);
                if let Some((index, Some(first), count, _)) = active.pop() {
                    let last = first.saturating_add(count.saturating_sub(1));
                    plans[index].marker_width = last.to_string().len().saturating_add(2);
                }
            }
            Event::End(TagEnd::Item) => {
                depth = depth.saturating_sub(1);
                if let Some((_, _, _, item_content_depth)) = active.last_mut() {
                    *item_content_depth = None;
                }
            }
            Event::Start(_) => depth = depth.saturating_add(1),
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    (plans.into(), code_block_closed)
}

/// Whether a pulldown-cmark fenced code block slice ends with a matching
/// CommonMark closing fence line (rather than being closed only by EOF while
/// streaming).
fn is_fenced_code_block_closed(raw: &str) -> bool {
    let mut lines = raw.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    let open_trimmed = strip_container_prefix(first);
    let open_char = match open_trimmed.as_bytes().first().copied() {
        Some(b'`') => '`',
        Some(b'~') => '~',
        _ => return false,
    };
    let open_len = open_trimmed
        .bytes()
        .take_while(|byte| *byte == open_char as u8)
        .count();
    if open_len < 3 {
        return false;
    }
    let Some(last) = lines.next_back() else {
        return false;
    };
    let close_trimmed = strip_container_prefix(last);
    let close_len = close_trimmed
        .bytes()
        .take_while(|byte| *byte == open_char as u8)
        .count();
    close_len >= open_len
        && close_trimmed[close_len..]
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\r'))
}

fn strip_container_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(after_quote) = trimmed.strip_prefix('>') {
            line = after_quote;
        } else {
            return trimmed;
        }
    }
}

struct ListState {
    next: Option<u64>,
    marker_width: usize,
    delimiter: char,
    loose: bool,
}

struct ItemState {
    /// Present until the item's first content line is emitted; its width stays
    /// behind as the continuation indent for every later line.
    marker: Option<StyledSpan>,
    marker_width: usize,
    quote_depth: usize,
}

struct Renderer<'a> {
    theme: &'a Theme,
    subdued: bool,
    width: u16,
    hyperlinks: bool,
    /// Whether an image reads as a link to it, marked as one.
    image_links: bool,
    after_inline_code: bool,
    /// How many spans stood before the image being read, so one with no words
    /// of its own is named by its file.
    image_from: usize,
    lines: Vec<StyledLine>,
    current: Vec<StyledSpan>,
    styles: Vec<Style>,
    lists: Vec<ListState>,
    list_plans: VecDeque<ListPlan>,
    code_block_closed: VecDeque<bool>,
    items: Vec<ItemState>,
    /// Destinations currently enclosing paint. `true` identifies an anchor;
    /// an Image nested inside one remains actionable through the outer Link.
    links: Vec<(String, bool)>,
    code_block: Option<CodeBlock>,
    source: Option<copy::SourceRange>,
    table: Option<Table>,
    quote_depth: usize,
    footnote_numbers: HashMap<String, usize>,
    footnote_lines: Vec<StyledLine>,
    in_footnote: bool,
    show_source: Option<&'a HashSet<usize>>,
    mermaid_count: usize,
    diagram_toggles: Vec<DiagramToggleLine>,
    footnote_diagram_toggles: Vec<DiagramToggleLine>,
}

struct CodeBlock {
    info: String,
    fenced: bool,
    closed: bool,
    content: String,
    source: Option<copy::SourceRange>,
}

#[derive(Default)]
struct Table {
    alignments: Vec<copy::ColumnAlignment>,
    rows: Vec<TableRow>,
    current_row: Option<TableRow>,
    current_cell: Option<TableCell>,
}

#[derive(Default)]
struct TableRow {
    header: bool,
    cells: Vec<TableCell>,
}

#[derive(Default)]
struct TableCell {
    spans: Vec<StyledSpan>,
    boundary: Option<copy::SourceRange>,
}

impl<'a> Renderer<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        theme: &'a Theme,
        subdued: bool,
        width: u16,
        hyperlinks: bool,
        list_plans: VecDeque<ListPlan>,
        code_block_closed: VecDeque<bool>,
        footnote_numbers: HashMap<String, usize>,
        show_source: Option<&'a HashSet<usize>>,
        mermaid_offset: usize,
    ) -> Self {
        Self {
            theme,
            subdued,
            width,
            hyperlinks,
            image_links: false,
            after_inline_code: false,
            image_from: 0,
            lines: Vec::new(),
            current: Vec::new(),
            styles: vec![theme.markdown.text],
            lists: Vec::new(),
            list_plans,
            code_block_closed,
            items: Vec::new(),
            links: Vec::new(),
            code_block: None,
            source: None,
            table: None,
            quote_depth: 0,
            footnote_numbers,
            footnote_lines: Vec::new(),
            in_footnote: false,
            show_source,
            mermaid_count: mermaid_offset,
            diagram_toggles: Vec::new(),
            footnote_diagram_toggles: Vec::new(),
        }
    }

    fn event(&mut self, event: Event<'_>) {
        let after_code = self.after_inline_code;
        self.after_inline_code = matches!(event, Event::Code(_));
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => self.text(text.as_ref(), after_code),
            Event::Code(code) => self.push(
                code.as_ref(),
                self.current_style().patch(self.theme.markdown.inline_code),
            ),
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                self.push(math.as_ref(), self.current_style())
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                self.push(html.as_ref(), self.current_style())
            }
            Event::FootnoteReference(label) => {
                let number = footnote_number(&self.footnote_numbers, label.as_ref());
                self.push(format!("[{number}]"), self.theme.text.subdued);
            }
            Event::SoftBreak => {
                if let Some(block) = &mut self.code_block {
                    block.content.push('\n');
                } else {
                    self.push(" ", self.current_style());
                }
            }
            Event::HardBreak => {
                if self.table.is_some() {
                    self.push(" ", self.current_style());
                } else {
                    self.flush_line();
                }
            }
            Event::Rule => {
                self.flush_line();
                self.push_chrome(
                    "─".repeat(usize::from(self.content_width())),
                    self.theme.markdown.rule,
                );
                self.flush_line();
                self.blank_line();
            }
            Event::TaskListMarker(checked) => self.task_marker(checked),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { level, .. } => {
                let spaced_before = matches!(level, HeadingLevel::H1 | HeadingLevel::H2);
                if self.has_pending_list_marker() {
                    if spaced_before {
                        self.blank_line_before_block();
                    }
                } else if spaced_before {
                    self.blank_line_before_block();
                } else {
                    self.flush_line();
                }
                self.push_style(self.heading_style(level));
            }
            Tag::CodeBlock(kind) => {
                self.flush_line();
                let closed = self.code_block_closed.pop_front().unwrap_or(false);
                let (fenced, info) = match &kind {
                    CodeBlockKind::Fenced(info) => (true, info.to_string()),
                    CodeBlockKind::Indented => (false, String::new()),
                };
                let is_mermaid = fenced && mermaid::is_mermaid_info(&info);
                self.code_block = Some(CodeBlock {
                    info,
                    fenced,
                    closed,
                    content: String::new(),
                    source: None,
                });
                if !is_mermaid
                    && let CodeBlockKind::Fenced(language) = kind
                    && !language.is_empty()
                {
                    // The label names the fence rather than belonging to the
                    // code, so a copy of the Code Block leaves it out.
                    self.push_chrome(language.as_ref(), self.theme.text.subdued);
                    self.flush_line();
                }
            }
            Tag::List(first) => {
                if self.has_pending_list_marker() {
                    if self.current.is_empty() {
                        self.emit_line(StyledLine::default());
                    } else {
                        self.flush_line();
                    }
                }
                let plan = self.list_plans.pop_front().unwrap_or(ListPlan {
                    marker_width: 2,
                    delimiter: '.',
                    loose: false,
                });
                self.lists.push(ListState {
                    next: first,
                    marker_width: plan.marker_width,
                    delimiter: plan.delimiter,
                    loose: plan.loose,
                });
            }
            Tag::Item => {
                self.flush_line();
                let (marker, marker_width, marker_style) = match self.lists.last_mut() {
                    Some(ListState {
                        next: Some(next),
                        marker_width,
                        delimiter,
                        ..
                    }) => {
                        let ordinal = format!("{next}{delimiter} ");
                        *next = next.saturating_add(1);
                        (
                            format!(
                                "{}{ordinal}",
                                " ".repeat(marker_width.saturating_sub(ordinal.len()))
                            ),
                            *marker_width,
                            self.theme.markdown.list_enumeration,
                        )
                    }
                    Some(list) => (
                        "• ".to_owned(),
                        list.marker_width,
                        self.theme.markdown.list_marker,
                    ),
                    None => ("• ".to_owned(), 2, self.theme.markdown.list_marker),
                };
                self.items.push(ItemState {
                    marker: Some(StyledSpan::chrome(marker, self.prose_style(marker_style))),
                    marker_width,
                    quote_depth: self.quote_depth,
                });
            }
            Tag::Emphasis => self.push_style(self.theme.markdown.emphasis),
            Tag::Strong => self.push_style(self.theme.markdown.strong),
            Tag::Strikethrough => {
                self.push_style(Style::default().add_modifier(Modifier::CROSSED_OUT));
            }
            Tag::Link { dest_url, .. } => {
                self.links.push((dest_url.into_string(), true));
                self.push_style(self.theme.markdown.link_text);
            }
            Tag::Image { dest_url, .. } => {
                self.push_chrome(
                    "[image: ",
                    self.current_style().patch(self.theme.markdown.image),
                );
                self.links.push((dest_url.into_string(), false));
                self.push_style(self.theme.markdown.image_text);
                self.image_from = self.spans_pushed();
            }
            Tag::BlockQuote(_) => {
                self.flush_line();
                self.quote_depth = self.quote_depth.saturating_add(1);
            }
            Tag::Table(alignments) => {
                self.flush_line();
                self.table = Some(Table {
                    alignments: alignments
                        .into_iter()
                        .map(copy::ColumnAlignment::from)
                        .collect(),
                    ..Table::default()
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.current_row = Some(TableRow {
                        header: true,
                        cells: Vec::new(),
                    });
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.current_row = Some(TableRow {
                        header: false,
                        cells: Vec::new(),
                    });
                }
            }
            Tag::TableCell => {
                if let Some(table) = &mut self.table {
                    table.current_cell = Some(TableCell::default());
                }
            }
            Tag::HtmlBlock => {}
            Tag::FootnoteDefinition(label) => {
                self.flush_line();
                self.in_footnote = true;
                let number = footnote_number(&self.footnote_numbers, label.as_ref());
                let marker = format!("  [{number}] ");
                let marker_width = marker.len();
                self.items.push(ItemState {
                    marker: Some(StyledSpan::chrome(
                        marker,
                        self.prose_style(self.theme.text.subdued),
                    )),
                    marker_width,
                    quote_depth: self.quote_depth,
                });
            }
            Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_line();
                self.blank_line();
            }
            TagEnd::Heading(level) => {
                self.pop_style();
                self.flush_line();
                if level == HeadingLevel::H1 {
                    self.blank_line();
                }
            }
            TagEnd::CodeBlock => {
                if let Some(block) = self.code_block.take() {
                    if block.fenced && mermaid::is_mermaid_info(&block.info) {
                        self.emit_mermaid_block(block);
                    } else {
                        self.emit_code_block(block, false);
                    }
                }
                self.blank_line();
            }
            TagEnd::List(_) => {
                self.remove_trailing_separator();
                self.lists.pop();
                if self
                    .lists
                    .last()
                    .is_none_or(|parent_list| parent_list.loose)
                {
                    self.blank_line();
                }
            }
            TagEnd::Item => {
                if self.current.is_empty() && self.has_pending_list_marker() {
                    self.emit_line(StyledLine::default());
                } else {
                    self.flush_line();
                }
                self.items.pop();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Link => self.close_destination(self.theme.markdown.link, None),
            TagEnd::Image if self.image_links => {
                if self.spans_pushed() == self.image_from
                    && let Some(name) = self
                        .links
                        .last()
                        .map(|(destination, _)| image_name(destination))
                {
                    self.push(name, self.current_style());
                }
                self.close_destination(self.theme.markdown.image, Some(" ↗]"));
            }
            TagEnd::Image => self.close_destination(self.theme.markdown.image, Some("]")),
            TagEnd::BlockQuote(_) => {
                self.flush_line();
                self.remove_trailing_separator();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                self.blank_line();
            }
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table
                    && let Some(mut cell) = table.current_cell.take()
                {
                    super::hyperlink::link_bare_urls(&mut cell.spans);
                    cell.boundary = self.source.clone();
                    if let Some(row) = &mut table.current_row {
                        row.cells.push(cell);
                    }
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table
                    && let Some(row) = table.current_row.take()
                {
                    table.rows.push(row);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    let mut lines = table.render(self.content_width(), self.theme);
                    if self.subdued {
                        for span in lines.iter_mut().flat_map(|line| &mut line.spans) {
                            span.style = self.prose_style(span.style);
                        }
                    }
                    for line in lines {
                        self.emit_line(line);
                    }
                }
                self.blank_line();
            }
            TagEnd::HtmlBlock => {}
            TagEnd::FootnoteDefinition => {
                self.flush_line();
                self.items.pop();
                self.in_footnote = false;
            }
            TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn text(&mut self, text: &str, after_code: bool) {
        if let Some(block) = &mut self.code_block {
            if let Some(source) = &self.source {
                match &mut block.source {
                    Some(existing) => existing.extend_to(source),
                    None => block.source = Some(source.clone()),
                }
            }
            block.content.push_str(text);
        } else if !self.image_links && text.contains(shaman_client_model::model_mention::PREFIX) {
            // A Markdown text event has one copy range. Slice it alongside
            // the painted spans so selecting just the reference stays exact.
            let source = self.source.take();
            let style = self.current_style();
            let mut offset = 0;
            for span in shaman_client_model::model_mention::spans(text)
                .filter(|span| !after_code || span.start != 0)
            {
                self.source = source.as_ref().map(|s| s.slice(offset..span.start));
                self.push(&text[offset..span.start], style);
                self.source = source.as_ref().map(|s| s.slice(span.clone()));
                offset = span.end;
                self.push(&text[span], style.patch(self.theme.accent.primary));
            }
            self.source = source.as_ref().map(|s| s.slice(offset..text.len()));
            self.push(&text[offset..], style);
            self.source = source;
        } else {
            self.push(text, self.current_style());
        }
    }

    fn emit_code_block(&mut self, block: CodeBlock, mermaid_highlight: bool) {
        let mut offset = 0;
        let flat_style = self.prose_style(self.theme.markdown.code_block);
        let lines = if self.subdued {
            syntax::flat_lines(&block.content, flat_style)
        } else if mermaid_highlight {
            mermaid::highlight(&block.content, self.theme, flat_style)
        } else {
            syntax::render(&block.content, &block.info, self.theme, flat_style)
        }
        .into_iter()
        .map(|line| {
            let mut line = StyledLine::from(line);
            for span in &mut line.spans {
                span.source = block
                    .source
                    .as_ref()
                    .map(|source| source.slice(offset..offset + span.content.len()));
                offset += span.content.len();
            }
            offset += 1;
            super::hyperlink::link_bare_urls(&mut line.spans);
            line
        })
        .collect::<Vec<_>>();
        for line in lines {
            self.emit_line(line);
        }
    }

    fn emit_mermaid_block(&mut self, block: CodeBlock) {
        let diagram_index = self.mermaid_count;
        self.mermaid_count = self.mermaid_count.saturating_add(1);
        let subdued = self.prose_style(self.theme.text.subdued);
        let action = self.prose_style(self.theme.action.primary);

        if !block.closed {
            // Wait for a complete fence before drawing; show readable source
            // while the fence is still streaming.
            self.emit_line(StyledLine::chrome(block.info.clone(), subdued));
            self.emit_code_block(block, true);
            return;
        }

        let showing_source = self
            .show_source
            .is_some_and(|set| set.contains(&diagram_index));
        match mermaid::render_unicode(&block.content, self.content_width()) {
            mermaid::DiagramOutcome::Rendered { meta, .. } if showing_source => {
                let header_line = self.output_lines().len();
                self.emit_line(StyledLine::from(vec![
                    StyledSpan::chrome(format!("mermaid · {}", meta.accessible_name()), subdued),
                    StyledSpan::chrome(" · ", subdued),
                    StyledSpan::chrome("Show diagram", action),
                ]));
                self.emit_code_block(block, true);
                let end_line = self.output_lines().len();
                self.record_diagram_toggle(DiagramToggleLine {
                    line: header_line,
                    end_line,
                    index: diagram_index,
                });
            }
            mermaid::DiagramOutcome::Rendered { meta, lines } => {
                let header_line = self.output_lines().len();
                self.emit_line(StyledLine::from(vec![
                    StyledSpan::chrome(meta.accessible_name(), subdued),
                    StyledSpan::chrome(" · ", subdued),
                    StyledSpan::chrome("Show source", action),
                ]));
                let diagram_style = self.prose_style(self.theme.markdown.text);
                let whole_source = block.source.as_ref().map(copy::SourceRange::whole);
                for text in lines {
                    let mut span = StyledSpan::text(text, diagram_style);
                    span.source = whole_source.clone();
                    self.emit_line(StyledLine::from(vec![span]));
                }
                let end_line = self.output_lines().len();
                self.record_diagram_toggle(DiagramToggleLine {
                    line: header_line,
                    end_line,
                    index: diagram_index,
                });
            }
            mermaid::DiagramOutcome::Fallback { reason } => {
                self.emit_line(StyledLine::chrome(format!("mermaid · {reason}"), subdued));
                self.emit_code_block(block, true);
            }
        }
    }

    fn record_diagram_toggle(&mut self, toggle: DiagramToggleLine) {
        if self.in_footnote {
            self.footnote_diagram_toggles.push(toggle);
        } else {
            self.diagram_toggles.push(toggle);
        }
    }

    /// How many spans the line, or the table cell, being written holds.
    fn spans_pushed(&self) -> usize {
        self.table
            .as_ref()
            .and_then(|table| table.current_cell.as_ref())
            .map_or(self.current.len(), |cell| cell.spans.len())
    }

    fn push_style(&mut self, style: Style) {
        self.styles.push(self.current_style().patch(style));
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn close_destination(&mut self, destination_style: Style, closing_chrome: Option<&str>) {
        self.pop_style();
        let destination_style = self.current_style().patch(destination_style);
        if let Some(closing_chrome) = closing_chrome {
            self.push_chrome(closing_chrome, destination_style);
        }
        if let Some((destination, _)) = self.links.pop() {
            if shaman_client_model::visuals::is_shaman_visual_uri(&destination) {
                return;
            }
            let target = super::clipboard::safe_hyperlink_target(&destination);
            if !self.hyperlinks || target.is_none() {
                let visible = destination
                    .chars()
                    .filter(|character| !character.is_control())
                    .collect::<String>();
                let mut span = StyledSpan::chrome(
                    format!(" ({})", visible.trim()),
                    self.prose_style(destination_style),
                )
                .with_target(target);
                span.source = self.source.clone();
                self.push_span(span);
            }
        }
    }

    fn current_style(&self) -> Style {
        *self
            .styles
            .last()
            .expect("Markdown style stack is non-empty")
    }

    fn prose_style(&self, style: Style) -> Style {
        if self.subdued {
            self.theme.text.subdued.add_modifier(style.add_modifier)
        } else {
            style
        }
    }

    fn heading_style(&self, level: HeadingLevel) -> Style {
        let modifiers = match level {
            HeadingLevel::H1 => Modifier::BOLD | Modifier::UNDERLINED,
            HeadingLevel::H2 | HeadingLevel::H3 => Modifier::BOLD,
            HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => {
                Modifier::BOLD | Modifier::DIM
            }
        };
        self.theme.markdown.heading.add_modifier(modifiers)
    }

    fn push(&mut self, content: impl Into<String>, style: Style) {
        let content = content.into();
        if !content.is_empty() {
            self.push_span(StyledSpan::text(content, self.prose_style(style)));
        }
    }

    fn push_chrome(&mut self, content: impl Into<String>, style: Style) {
        let content = content.into();
        if !content.is_empty() {
            self.push_span(StyledSpan::chrome(content, self.prose_style(style)));
        }
    }

    fn task_marker(&mut self, checked: bool) {
        let marker = if checked { "[x] " } else { "[ ] " };
        let style = self.prose_style(self.theme.markdown.list_marker);
        if let Some(item) = self.items.last_mut()
            && item.marker.is_some()
        {
            item.marker_width = item.marker_width.max(marker.len());
            item.marker = Some(StyledSpan::chrome(
                format!(
                    "{}{}",
                    " ".repeat(item.marker_width.saturating_sub(marker.len())),
                    marker
                ),
                style,
            ));
        } else {
            self.push_chrome(marker, self.theme.markdown.list_marker);
        }
    }

    fn push_span(&mut self, mut span: StyledSpan) {
        span.source = self.source.clone();
        if span.target.is_none()
            && let Some(target) = self
                .links
                .iter()
                .rev()
                .find(|(_, anchor)| *anchor)
                .or_else(|| self.links.last())
                .and_then(|(target, _)| super::clipboard::safe_hyperlink_target(target))
        {
            span.target = Some(target.to_owned());
        }
        if let Some(cell) = self
            .table
            .as_mut()
            .and_then(|table| table.current_cell.as_mut())
        {
            cell.spans.push(span);
        } else {
            self.current.push(span);
        }
    }

    fn flush_line(&mut self) {
        if !self.current.is_empty() {
            let mut spans = std::mem::take(&mut self.current);
            super::hyperlink::link_bare_urls(&mut spans);
            let line = StyledLine::from(spans);
            self.emit_line(line);
        }
    }

    fn blank_line(&mut self) {
        self.flush_line();
        if !self
            .output_lines()
            .last()
            .is_some_and(|line| self.is_separator(line))
        {
            self.emit_separator();
        }
    }

    fn blank_line_before_block(&mut self) {
        self.flush_line();
        if !self.output_lines().is_empty() {
            self.blank_line();
        }
    }

    fn emit_line(&mut self, mut line: StyledLine) {
        let prefix = self.structural_prefix(true);
        line.spans.splice(0..0, prefix);
        self.output_lines_mut().push(line);
    }

    fn emit_separator(&mut self) {
        let line = StyledLine {
            spans: self.structural_prefix(false),
            ..StyledLine::default()
        };
        self.output_lines_mut().push(line);
    }

    fn structural_prefix(&mut self, content: bool) -> Vec<StyledSpan> {
        let indent_style = self.prose_style(self.theme.markdown.text);
        let quote_style = self.prose_style(self.theme.markdown.block_quote);
        let mut prefix = Vec::new();
        // Quote depth records where an Item began so nested containers retain
        // source order: outer quote, parent Item indent, then inner quote.
        for depth in 0..=self.quote_depth {
            for item in self
                .items
                .iter_mut()
                .filter(|item| item.quote_depth == depth)
            {
                prefix.push(if content {
                    item.marker.take().unwrap_or_else(|| {
                        StyledSpan::chrome(" ".repeat(item.marker_width), indent_style)
                    })
                } else {
                    StyledSpan::chrome(" ".repeat(item.marker_width), indent_style)
                });
            }
            if depth < self.quote_depth {
                prefix.push(StyledSpan::chrome("│ ", quote_style));
            }
        }
        prefix
    }

    fn has_pending_list_marker(&self) -> bool {
        self.items.last().is_some_and(|item| item.marker.is_some())
    }

    fn is_separator(&self, line: &StyledLine) -> bool {
        line.spans.iter().all(|span| {
            span.chrome && (span.content == "│ " || span.content.chars().all(char::is_whitespace))
        })
    }

    fn remove_trailing_separator(&mut self) {
        if self
            .output_lines()
            .last()
            .is_some_and(|line| self.is_separator(line))
        {
            self.output_lines_mut().pop();
        }
    }

    fn output_lines(&self) -> &[StyledLine] {
        if self.in_footnote {
            &self.footnote_lines
        } else {
            &self.lines
        }
    }

    fn output_lines_mut(&mut self) -> &mut Vec<StyledLine> {
        if self.in_footnote {
            &mut self.footnote_lines
        } else {
            &mut self.lines
        }
    }

    fn content_width(&self) -> u16 {
        let prefix = self
            .items
            .iter()
            .map(|item| item.marker_width)
            .sum::<usize>()
            .saturating_add(self.quote_depth.saturating_mul(2));
        let prefix = u16::try_from(prefix).unwrap_or(u16::MAX);
        self.width.saturating_sub(prefix)
    }

    fn finish(mut self) -> RenderedMarkdown {
        self.flush_line();
        while self
            .lines
            .last()
            .is_some_and(|line| self.is_separator(line))
        {
            self.lines.pop();
        }
        while self
            .footnote_lines
            .last()
            .is_some_and(|line| self.is_separator(line))
        {
            self.footnote_lines.pop();
        }
        if !self.footnote_lines.is_empty() {
            let mut rule = StyledLine::default();
            rule.spans.push(StyledSpan::chrome(
                "─".repeat(usize::from(self.width)),
                self.prose_style(self.theme.markdown.rule),
            ));
            self.lines.push(rule);
            let offset = self.lines.len();
            self.diagram_toggles
                .extend(self.footnote_diagram_toggles.into_iter().map(|toggle| {
                    DiagramToggleLine {
                        line: toggle.line + offset,
                        end_line: toggle.end_line + offset,
                        index: toggle.index,
                    }
                }));
            self.lines.append(&mut self.footnote_lines);
        }
        RenderedMarkdown {
            lines: self.lines,
            diagram_toggles: self.diagram_toggles,
            mermaid_end: self.mermaid_count,
        }
    }
}

const MIN_TABLE_COLUMN_WIDTH: usize = 3;

impl TableCell {
    fn width(&self) -> usize {
        self.spans.iter().map(StyledSpan::width).sum()
    }

    fn line(&self, header: bool, theme: &Theme) -> StyledLine {
        let mut spans = self.spans.clone();
        if header {
            for span in &mut spans {
                span.style = span.style.patch(theme.markdown.strong);
            }
        }
        StyledLine::from(spans)
    }
}

impl Table {
    fn render(self, width: u16, theme: &Theme) -> Vec<StyledLine> {
        let columns = self
            .rows
            .iter()
            .map(|row| row.cells.len())
            .chain(std::iter::once(self.alignments.len()))
            .max()
            .unwrap_or(0);
        if columns == 0 {
            return Vec::new();
        }
        let natural = (0..columns)
            .map(|column| {
                self.rows
                    .iter()
                    .filter_map(|row| row.cells.get(column))
                    .map(TableCell::width)
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect::<Vec<_>>();
        let minimum = natural
            .iter()
            .map(|width| (*width).min(MIN_TABLE_COLUMN_WIDTH))
            .collect::<Vec<_>>();
        let available = usize::from(width);
        if table_width(&minimum) > available {
            return self.render_pipe(columns, theme);
        }
        let widths = fit_table_widths(&natural, &minimum, available);
        self.render_bordered(&widths, theme)
    }

    fn render_bordered(self, widths: &[usize], theme: &Theme) -> Vec<StyledLine> {
        let mut lines = vec![table_rule('┌', '┬', '┐', widths, theme)];
        for row in &self.rows {
            lines.extend(self.render_row(row, widths, theme));
            if row.header {
                lines.push(table_rule('├', '┼', '┤', widths, theme));
            }
        }
        lines.push(table_rule('└', '┴', '┘', widths, theme));
        lines
    }

    fn render_row(&self, row: &TableRow, widths: &[usize], theme: &Theme) -> Vec<StyledLine> {
        let cells = widths
            .iter()
            .enumerate()
            .map(|(column, width)| {
                row.cells.get(column).map_or_else(
                    || vec![Vec::new()],
                    |cell| wrapped_cell(cell, *width, row.header, theme),
                )
            })
            .collect::<Vec<_>>();
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        (0..height)
            .map(|line_index| {
                let mut spans = vec![StyledSpan::chrome("│", theme.border.subdued)];
                for (column, width) in widths.iter().copied().enumerate() {
                    let content = cells[column].get(line_index).cloned().unwrap_or_default();
                    let content_width = content.iter().map(StyledSpan::width).sum::<usize>();
                    let remaining = width.saturating_sub(content_width);
                    let alignment = self
                        .alignments
                        .get(column)
                        .copied()
                        .unwrap_or(copy::ColumnAlignment::None);
                    let (leading, trailing) = alignment_padding(alignment, remaining);
                    let padding_style = if row.header {
                        theme.markdown.text.patch(theme.markdown.strong)
                    } else {
                        theme.markdown.text
                    };
                    spans.push(StyledSpan::chrome(" ", padding_style));
                    push_padding(&mut spans, leading, padding_style);
                    spans.extend(content);
                    push_padding(&mut spans, trailing, padding_style);
                    let mut boundary = StyledSpan::chrome(" ", padding_style);
                    if line_index + 1 == cells[column].len() {
                        // A selected empty cell still needs one painted byte
                        // that names its copy node. Keep that witness no longer
                        // than the one byte mapped here; the builder's complete
                        // `" | "` range must never describe wider padding.
                        boundary.source = row
                            .cells
                            .get(column)
                            .and_then(|cell| cell.boundary.as_ref())
                            .map(|source| source.slice(0..1));
                    }
                    spans.push(boundary);
                    spans.push(StyledSpan::chrome("│", theme.border.subdued));
                }
                StyledLine::from(spans)
            })
            .collect()
    }

    fn render_pipe(self, columns: usize, theme: &Theme) -> Vec<StyledLine> {
        let mut lines = Vec::new();
        for row in &self.rows {
            lines.push(pipe_row(row, columns, theme));
            if row.header {
                let separator = (0..columns)
                    .map(|column| {
                        self.alignments
                            .get(column)
                            .unwrap_or(&copy::ColumnAlignment::None)
                            .separator()
                    })
                    .collect::<Vec<_>>()
                    .join(" | ");
                lines.push(StyledLine::chrome(
                    format!("| {separator} |"),
                    theme.border.subdued,
                ));
            }
        }
        lines
    }
}

fn table_width(widths: &[usize]) -> usize {
    widths
        .iter()
        .sum::<usize>()
        .saturating_add(widths.len().saturating_mul(3))
        .saturating_add(1)
}

fn fit_table_widths(natural: &[usize], minimum: &[usize], available: usize) -> Vec<usize> {
    let overhead = natural.len().saturating_mul(3).saturating_add(1);
    let content_budget = available.saturating_sub(overhead);
    let mut low = 0;
    let mut high = natural.iter().copied().max().unwrap_or(0);
    while low < high {
        let cap = low + (high - low).div_ceil(2);
        let used = natural
            .iter()
            .zip(minimum)
            .map(|(natural, minimum)| (*natural).min(cap).max(*minimum))
            .sum::<usize>();
        if used <= content_budget {
            low = cap;
        } else {
            high = cap - 1;
        }
    }
    let mut widths = natural
        .iter()
        .zip(minimum)
        .map(|(natural, minimum)| (*natural).min(low).max(*minimum))
        .collect::<Vec<_>>();
    let mut remaining = content_budget.saturating_sub(widths.iter().sum());
    for (width, natural) in widths.iter_mut().zip(natural) {
        if remaining == 0 {
            break;
        }
        if *width < *natural {
            *width += 1;
            remaining -= 1;
        }
    }
    widths
}

fn table_rule(
    left: char,
    junction: char,
    right: char,
    widths: &[usize],
    theme: &Theme,
) -> StyledLine {
    let mut rule = left.to_string();
    rule.push_str(
        &widths
            .iter()
            .map(|width| "─".repeat(width.saturating_add(2)))
            .collect::<Vec<_>>()
            .join(&junction.to_string()),
    );
    rule.push(right);
    StyledLine::chrome(rule, theme.border.subdued)
}

fn wrapped_cell(
    cell: &TableCell,
    width: usize,
    header: bool,
    theme: &Theme,
) -> Vec<Vec<StyledSpan>> {
    let line = cell.line(header, theme);
    if line.spans.is_empty() {
        return vec![Vec::new()];
    }
    StyledLayout::new(&line, u16::try_from(width).unwrap_or(u16::MAX))
        .rows()
        .iter()
        .map(|row| {
            let mut spans = Vec::new();
            if row.indent > 0 {
                spans.push(StyledSpan::chrome(
                    " ".repeat(row.indent),
                    theme.markdown.text,
                ));
            }
            spans.extend(line.slice(row.start..row.end).spans);
            spans
        })
        .collect()
}

fn alignment_padding(alignment: copy::ColumnAlignment, space: usize) -> (usize, usize) {
    match alignment {
        copy::ColumnAlignment::None | copy::ColumnAlignment::Left => (0, space),
        copy::ColumnAlignment::Center => (space / 2, space - space / 2),
        copy::ColumnAlignment::Right => (space, 0),
    }
}

fn push_padding(spans: &mut Vec<StyledSpan>, width: usize, style: Style) {
    if width > 0 {
        spans.push(StyledSpan::chrome(" ".repeat(width), style));
    }
}

fn pipe_row(row: &TableRow, columns: usize, theme: &Theme) -> StyledLine {
    let mut spans = vec![StyledSpan::chrome("| ", theme.border.subdued)];
    for column in 0..columns {
        if let Some(cell) = row.cells.get(column) {
            spans.extend(cell.line(row.header, theme).spans);
        }
        let mut boundary = StyledSpan::chrome(" | ", theme.border.subdued);
        boundary.source = row.cells.get(column).and_then(|cell| cell.boundary.clone());
        spans.push(boundary);
    }
    StyledLine::from(spans)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use ratatui::style::{Color, Modifier};

    use crate::protocol::TextSelectionPlainText;
    use crate::tui::text_layout::StyledLayout;

    thread_local! {
        /// How many copy Documents this thread has begun building, so a test
        /// can tell a projection that painted one from a count that built none.
        static COPY_DOCUMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn count_copy_document() {
        COPY_DOCUMENTS.with(|count| count.set(count.get() + 1));
    }

    /// How many copy Documents `paint` began building.
    pub(in crate::tui) fn copy_documents_during(paint: impl FnOnce()) -> usize {
        let before = COPY_DOCUMENTS.with(std::cell::Cell::get);
        paint();
        COPY_DOCUMENTS.with(std::cell::Cell::get) - before
    }

    // These tests assert paint, independently of the source metadata exercised
    // through rendered Application selections in the integration suite.
    fn painted(mut lines: Vec<StyledLine>) -> Vec<StyledLine> {
        for line in &mut lines {
            line.markdown = None;
            for span in &mut line.spans {
                span.source = None;
                span.target = None;
            }
        }
        lines
    }

    fn render(content: &str, theme: &Theme) -> Vec<StyledLine> {
        painted(super::render(content, theme, 80))
    }

    fn render_reasoning(content: &str, theme: &Theme) -> Vec<StyledLine> {
        painted(super::render_reasoning(content, theme, 80))
    }

    fn line_texts(lines: &[StyledLine]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_str())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn painting_without_a_copy_document_paints_the_same_lines() {
        let theme = Theme::system();
        let corpus = [
            "",
            "One sentence.\n\n\n",
            "# Heading\n\n- one\n  - nested\n\n10. ten\n\n> quoted\n> > deeper",
            "```rust\nfn main() {}\n\n```\n\n    indented\n\n---",
            "| a | b |\n|---|:-:|\n| a cell long enough to wrap | [link](https://example.com/x) |",
            "Note[^1] <b>bold</b> <!-- gone --> ![image](https://example.com/i.png)\n\n[^1]: Here.",
            "```mermaid\nflowchart TD\n  A[Start] --> B[End]\n```",
        ];
        let without_sources = |mut lines: Vec<StyledLine>| {
            for line in &mut lines {
                line.markdown = None;
                for span in &mut line.spans {
                    span.source = None;
                }
            }
            lines
        };
        for content in corpus {
            for width in [0, 3, 12, 40, 120] {
                for hyperlinks in [false, true] {
                    for subdued in [false, true] {
                        let (rendered, document) =
                            paint(content, &theme, subdued, width, hyperlinks, false, None, 0);
                        assert!(document.is_none());
                        assert_eq!(
                            rendered.lines,
                            without_sources(
                                render_prose(content, &theme, subdued, width, hyperlinks, None, 0)
                                    .lines
                            ),
                            "{content:?} at {width} columns"
                        );
                    }
                    assert_eq!(
                        reasoning_line_count(content, &theme, width, hyperlinks),
                        super::render_reasoning_with_hyperlinks(content, &theme, width, hyperlinks)
                            .len(),
                        "{content:?} at {width} columns"
                    );
                }
            }
        }
    }

    #[test]
    fn each_heading_level_paints_its_distinguishing_modifiers() {
        let theme = Theme::system();
        let distinguishing = Modifier::BOLD | Modifier::UNDERLINED | Modifier::DIM;

        for (markdown, expected) in [
            ("# H1", Modifier::BOLD | Modifier::UNDERLINED),
            ("## H2", Modifier::BOLD),
            ("### H3", Modifier::BOLD),
            ("#### H4", Modifier::BOLD | Modifier::DIM),
            ("##### H5", Modifier::BOLD | Modifier::DIM),
            ("###### H6", Modifier::BOLD | Modifier::DIM),
        ] {
            let lines = render(markdown, &theme);
            let heading = &lines[0].spans[0];

            assert!(!heading.chrome);
            assert_eq!(heading.style.fg, theme.markdown.heading.fg);
            assert_eq!(heading.style.add_modifier & distinguishing, expected);
        }
    }

    #[test]
    fn heading_modifiers_compose_with_nested_inline_emphasis() {
        let theme = Theme::system();

        let lines = render("#### faded *soft* and **strong**", &theme);
        let soft = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "soft")
            .expect("emphasized heading text remains a distinct span");
        let strong = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "strong")
            .expect("strong heading text remains a distinct span");

        assert!(soft.style.add_modifier.contains(Modifier::BOLD));
        assert!(soft.style.add_modifier.contains(Modifier::DIM));
        assert!(soft.style.add_modifier.contains(Modifier::ITALIC));
        assert!(strong.style.add_modifier.contains(Modifier::BOLD));
        assert!(strong.style.add_modifier.contains(Modifier::DIM));
    }

    #[test]
    fn heading_levels_apply_only_their_decided_block_spacing() {
        let theme = Theme::system();
        let lines = render(
            "### before h2\n## h2\n### after h2\n# h1\n#### after h1",
            &theme,
        );
        let text = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(
            text,
            ["before h2", "", "h2", "after h2", "", "h1", "", "after h1",]
        );
    }

    #[test]
    fn a_leading_h1_or_h2_does_not_create_a_blank_message_row() {
        let theme = Theme::system();

        for heading in ["# first", "## first"] {
            let lines = render(heading, &theme);
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].spans[0].content, "first");
        }
    }

    #[test]
    fn every_heading_level_stays_on_its_list_marker_line() {
        let theme = Theme::system();

        for (markdown, title) in [
            ("- # H1", "H1"),
            ("- ## H2", "H2"),
            ("- ### H3", "H3"),
            ("- #### H4", "H4"),
            ("- ##### H5", "H5"),
            ("- ###### H6", "H6"),
        ] {
            let lines = render(markdown, &theme);
            assert_eq!(lines.len(), 1, "{markdown}");
            assert_eq!(lines[0].spans[0].content, "• ", "{markdown}");
            assert_eq!(lines[0].spans[1].content, title, "{markdown}");
        }
    }

    #[test]
    fn h1_and_h2_spacing_precedes_a_pending_list_marker() {
        let theme = Theme::system();
        let lines = render(
            "- ### before h2\n- ## h2\n- #### after h2\n- # h1\n- ##### after h1",
            &theme,
        );
        let text = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(
            text,
            [
                "• before h2",
                "  ",
                "• h2",
                "• after h2",
                "  ",
                "• h1",
                "  ",
                "• after h1",
            ]
        );
    }

    #[test]
    fn heading_in_a_quoted_list_keeps_all_structural_prefixes_on_one_line() {
        let theme = Theme::system();

        let lines = render("> - ## Title", &theme);

        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0],
            StyledLine::from(vec![
                StyledSpan::chrome("│ ", theme.markdown.block_quote),
                StyledSpan::chrome("• ", theme.markdown.list_marker),
                StyledSpan::text("Title", theme.markdown.heading),
            ])
        );
    }

    #[test]
    fn lists_paint_markers_as_chrome_and_use_markdown_text_for_the_item_body() {
        let theme = Theme::system();

        let lines = render("- first\n- second", &theme);

        assert_eq!(
            lines,
            vec![
                StyledLine::from(vec![
                    StyledSpan::chrome("• ", theme.markdown.list_marker),
                    StyledSpan::text("first", theme.markdown.text),
                ]),
                StyledLine::from(vec![
                    StyledSpan::chrome("• ", theme.markdown.list_marker),
                    StyledSpan::text("second", theme.markdown.text),
                ]),
            ]
        );
        assert!(lines.iter().all(|line| line.spans[0].chrome));
        assert!(lines.iter().all(|line| !line.spans[1].chrome));
    }

    #[test]
    fn nested_item_continuation_paragraphs_keep_all_ancestor_marker_widths() {
        let theme = Theme::system();
        let lines = render("- outer\n  - nested b\n\n    continuation", &theme);

        assert_eq!(
            line_texts(&lines),
            ["• outer", "  • nested b", "    ", "    continuation"]
        );
    }

    #[test]
    fn an_item_whose_only_content_is_a_nested_list_keeps_markers_on_separate_lines() {
        let theme = Theme::system();
        let lines = render("- - inner", &theme);

        assert_eq!(line_texts(&lines), ["• ", "  • inner"]);
    }

    #[test]
    fn tight_and_loose_lists_have_distinct_item_spacing() {
        let theme = Theme::system();

        let tight = render("- first\n- second", &theme);
        let loose = render("- first\n\n- second", &theme);

        assert_eq!(line_texts(&tight), ["• first", "• second"]);
        assert_eq!(line_texts(&loose), ["• first", "  ", "• second"]);
    }

    #[test]
    fn a_loose_nested_list_does_not_add_spacing_to_its_tight_parent() {
        let theme = Theme::system();
        let lines = render("- outer\n  - inner one\n\n  - inner two\n- sibling", &theme);

        assert_eq!(
            line_texts(&lines),
            [
                "• outer",
                "  • inner one",
                "    ",
                "  • inner two",
                "• sibling",
            ]
        );
    }

    #[test]
    fn a_nested_list_keeps_the_loose_parent_boundary_before_its_sibling() {
        let theme = Theme::system();
        let lines = render("- outer\n\n  - inner\n\n- sibling", &theme);

        assert_eq!(
            line_texts(&lines),
            ["• outer", "  ", "  • inner", "  ", "• sibling"]
        );
    }

    #[test]
    fn a_nested_list_keeps_the_loose_parent_boundary_before_a_continuation() {
        let theme = Theme::system();
        let lines = render("- outer\n  - inner\n\n  continuation", &theme);

        assert_eq!(
            line_texts(&lines),
            ["• outer", "  ", "  • inner", "  ", "  continuation"]
        );
    }

    #[test]
    fn twelve_ordered_items_right_align_to_the_widest_marker() {
        let theme = Theme::system();
        let markdown = (1..=12)
            .map(|number| format!("{number}. item {number}"))
            .collect::<Vec<_>>()
            .join("\n");

        let lines = render(&markdown, &theme);

        assert_eq!(lines.len(), 12);
        assert_eq!(line_texts(&lines)[0], " 1. item 1");
        assert_eq!(line_texts(&lines)[8], " 9. item 9");
        assert_eq!(line_texts(&lines)[9], "10. item 10");
        assert_eq!(line_texts(&lines)[11], "12. item 12");
    }

    #[test]
    fn task_marker_width_and_list_quote_order_flow_into_nested_lines() {
        let theme = Theme::system();
        let task = render("- [x] parent\n  - child", &theme);
        let ordered = render("10. parent\n    - child", &theme);
        let quote = render("> - item\n>   > nested quote", &theme);

        assert_eq!(line_texts(&task), ["[x] parent", "    • child"]);
        assert_eq!(line_texts(&ordered), ["10. parent", "    • child"]);
        assert_eq!(line_texts(&quote), ["│ • item", "│   │ nested quote"]);
    }

    #[test]
    fn parent_marker_width_prefixes_code_and_reserves_table_width() {
        let theme = Theme::system();
        let code = render("- ```rust\n  let answer = 42;\n  ```", &theme);
        assert_eq!(line_texts(&code), ["• rust", "  let answer = 42;"]);

        let table = super::render(
            "- table:\n\n  | first-column | second |\n  | --- | --- |\n  | alpha beta gamma | value |",
            &theme,
            28,
        );
        let table_lines = table
            .iter()
            .filter(|line| {
                line.spans.iter().any(|span| span.content.contains('┌'))
                    || line.spans.iter().any(|span| span.content.contains('│'))
                    || line.spans.iter().any(|span| span.content.contains('└'))
            })
            .collect::<Vec<_>>();
        assert!(!table_lines.is_empty());
        assert!(table_lines.iter().all(|line| line.width() <= 28));
        assert!(table_lines.iter().all(|line| line.spans[0].content == "  "));
    }

    #[test]
    fn parenthesized_ordinals_wrap_beneath_their_text() {
        let theme = Theme::system();
        let lines = super::render(
            "9) first item that wraps onto another row\n10) second",
            &theme,
            20,
        );
        let layout = StyledLayout::new(&lines[0], 20);

        assert_eq!(
            line_texts(&lines)[0],
            " 9) first item that wraps onto another row"
        );
        assert_eq!(line_texts(&lines)[1], "10) second");
        assert_eq!(
            layout
                .rows()
                .iter()
                .map(|row| {
                    (
                        row.indent,
                        row.line
                            .spans
                            .iter()
                            .map(|span| span.content.as_ref())
                            .collect::<String>(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                (0, " 9) first item that".into()),
                (4, "    wraps onto".into()),
                (4, "    another row".into()),
            ]
        );
    }

    #[test]
    fn task_items_replace_bullets_with_ascii_checkbox_chrome() {
        let theme = Theme::system();

        let lines = render("- [ ] pending\n- [x] done", &theme);

        assert_eq!(
            lines,
            vec![
                StyledLine::from(vec![
                    StyledSpan::chrome("[ ] ", theme.markdown.list_marker),
                    StyledSpan::text("pending", theme.markdown.text),
                ]),
                StyledLine::from(vec![
                    StyledSpan::chrome("[x] ", theme.markdown.list_marker),
                    StyledSpan::text("done", theme.markdown.text),
                ]),
            ]
        );
    }

    #[test]
    fn wrapped_task_text_hangs_beneath_the_checkbox() {
        let theme = Theme::system();
        let lines = super::render("- [x] first task that wraps onto another row", &theme, 20);

        let layout = StyledLayout::new(&lines[0], 20);
        let rows = layout.rows();
        assert_eq!(
            rows.iter()
                .map(|row| {
                    (
                        row.indent,
                        row.line
                            .spans
                            .iter()
                            .map(|span| span.content.as_ref())
                            .collect::<String>(),
                    )
                })
                .collect::<Vec<_>>(),
            [
                (0, "[x] first task that".into()),
                (4, "    wraps onto".into()),
                (4, "    another row".into()),
            ]
        );
    }

    #[test]
    fn quotes_paint_the_bar_as_chrome_and_the_words_as_text() {
        let theme = Theme::system();

        let lines = render("> quoted words", &theme);

        assert_eq!(
            lines,
            vec![StyledLine::from(vec![
                StyledSpan::chrome("│ ", theme.markdown.block_quote),
                StyledSpan::text("quoted words", theme.markdown.text),
            ])]
        );
        assert!(lines[0].spans[0].chrome);
        assert!(!lines[0].spans[1].chrome);
    }

    #[test]
    fn nested_quotes_prefix_each_line_at_its_depth() {
        let theme = Theme::system();

        let lines = render("> > nested words", &theme);

        assert_eq!(
            lines,
            vec![StyledLine::from(vec![
                StyledSpan::chrome("│ ", theme.markdown.block_quote),
                StyledSpan::chrome("│ ", theme.markdown.block_quote),
                StyledSpan::text("nested words", theme.markdown.text),
            ])]
        );
    }

    #[test]
    fn quote_prefixes_both_list_items_without_dangling_lines() {
        let theme = Theme::system();

        let lines = render("> - first\n> - second", &theme);

        assert_eq!(
            lines,
            vec![
                StyledLine::from(vec![
                    StyledSpan::chrome("│ ", theme.markdown.block_quote),
                    StyledSpan::chrome("• ", theme.markdown.list_marker),
                    StyledSpan::text("first", theme.markdown.text),
                ]),
                StyledLine::from(vec![
                    StyledSpan::chrome("│ ", theme.markdown.block_quote),
                    StyledSpan::chrome("• ", theme.markdown.list_marker),
                    StyledSpan::text("second", theme.markdown.text),
                ]),
            ]
        );
    }

    #[test]
    fn quote_prefixes_fence_labels_and_every_code_line() {
        let theme = Theme::system();

        let lines = render("> ```rust\n> let answer = 42;\n> ```", &theme);
        let text = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(text, ["│ rust", "│ let answer = 42;"]);
        assert!(lines.iter().all(|line| {
            line.spans
                .first()
                .is_some_and(|span| span.chrome && span.content == "│ ")
        }));
    }

    #[test]
    fn quote_keeps_its_bar_on_authored_paragraph_separators() {
        let theme = Theme::system();

        let lines = render("> first\n>\n> second", &theme);
        let text = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_str())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();

        assert_eq!(text, ["│ first", "│ ", "│ second"]);
        assert!(lines[1].spans[0].chrome);
    }

    #[test]
    fn nested_quote_tables_fit_after_their_prefix_width_is_reserved() {
        let theme = Theme::system();
        let markdown =
            "> > | first-column | second |\n> > | --- | --- |\n> > | alpha beta gamma | value |";

        let lines = super::render(markdown, &theme, 28);

        assert!(lines.len() > 3, "the table keeps its bordered projection");
        assert!(lines.iter().all(|line| line.width() <= 28));
        assert!(lines.iter().all(|line| {
            line.spans.first().is_some_and(|span| span.content == "│ ")
                && line.spans.get(1).is_some_and(|span| span.content == "│ ")
        }));
    }

    #[test]
    fn tables_paint_light_borders_and_padding_as_chrome() {
        let theme = Theme::system();
        let header = theme.markdown.text.patch(theme.markdown.strong);

        let lines = render("| Name | Value |\n| :--- | ---: |\n| alpha | 42 |", &theme);

        assert_eq!(
            lines,
            vec![
                StyledLine::chrome("┌───────┬───────┐", theme.border.subdued),
                StyledLine::from(vec![
                    StyledSpan::chrome("│", theme.border.subdued),
                    StyledSpan::chrome(" ", header),
                    StyledSpan::text("Name", header),
                    StyledSpan::chrome(" ", header),
                    StyledSpan::chrome(" ", header),
                    StyledSpan::chrome("│", theme.border.subdued),
                    StyledSpan::chrome(" ", header),
                    StyledSpan::text("Value", header),
                    StyledSpan::chrome(" ", header),
                    StyledSpan::chrome("│", theme.border.subdued),
                ]),
                StyledLine::chrome("├───────┼───────┤", theme.border.subdued),
                StyledLine::from(vec![
                    StyledSpan::chrome("│", theme.border.subdued),
                    StyledSpan::chrome(" ", theme.markdown.text),
                    StyledSpan::text("alpha", theme.markdown.text),
                    StyledSpan::chrome(" ", theme.markdown.text),
                    StyledSpan::chrome("│", theme.border.subdued),
                    StyledSpan::chrome(" ", theme.markdown.text),
                    StyledSpan::chrome("   ", theme.markdown.text),
                    StyledSpan::text("42", theme.markdown.text),
                    StyledSpan::chrome(" ", theme.markdown.text),
                    StyledSpan::chrome("│", theme.border.subdued),
                ]),
                StyledLine::chrome("└───────┴───────┘", theme.border.subdued),
            ]
        );
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter(|span| span.content.chars().any(|character| {
                    matches!(
                        character,
                        '┌' | '─' | '┬' | '┐' | '│' | '├' | '┼' | '┤' | '└' | '┴' | '┘'
                    )
                }))
                .all(|span| span.chrome)
        );
    }

    #[test]
    fn tables_measure_columns_and_honor_each_alignment() {
        let theme = Theme::system();
        let lines = render(
            "| Left | Center | Right | None |\n| :--- | :---: | ---: | --- |\n| a | b | c | d |",
            &theme,
        );

        assert_eq!(
            lines
                .iter()
                .map(StyledLine::written_text)
                .collect::<Vec<_>>(),
            [
                "┌──────┬────────┬───────┬──────┐",
                "│ Left │ Center │ Right │ None │",
                "├──────┼────────┼───────┼──────┤",
                "│ a    │   b    │     c │ d    │",
                "└──────┴────────┴───────┴──────┘",
            ]
        );
        for header in &lines[1].spans {
            if !header.chrome {
                assert!(header.style.add_modifier.contains(Modifier::BOLD));
            }
        }
    }

    #[test]
    fn a_wide_table_wraps_its_widest_column_inside_continuous_borders() {
        let theme = Theme::system();
        let lines = painted(super::render(
            "| Name | Value |\n| --- | --- |\n| alpha beta gamma | delta |",
            &theme,
            22,
        ));

        assert_eq!(
            lines
                .iter()
                .map(StyledLine::written_text)
                .collect::<Vec<_>>(),
            [
                "┌────────────┬───────┐",
                "│ Name       │ Value │",
                "├────────────┼───────┤",
                "│ alpha beta │ delta │",
                "│ gamma      │       │",
                "└────────────┴───────┘",
            ]
        );
        assert!(lines.iter().all(|line| line.width() <= 22));
    }

    #[test]
    fn a_table_falls_back_to_pipe_text_only_below_its_column_floor() {
        let theme = Theme::system();
        let source = "| Name | Value |\n| --- | --- |\n| alpha beta gamma | delta |";

        let at_floor = painted(super::render(source, &theme, 13));
        assert!(at_floor[0].written_text().starts_with('┌'));
        assert!(at_floor.iter().all(|line| line.width() <= 13));

        let below_floor = painted(super::render(source, &theme, 12));
        assert_eq!(
            below_floor
                .iter()
                .map(StyledLine::written_text)
                .collect::<Vec<_>>(),
            [
                "| Name | Value | ",
                "| --- | --- |",
                "| alpha beta gamma | delta | ",
            ]
        );
        assert!(StyledLayout::new(&below_floor[2], 12).row_count() > 1);
    }

    #[test]
    fn table_measurement_uses_terminal_width_for_multibyte_cells() {
        let theme = Theme::system();
        let lines = render("| A | B |\n| --- | --- |\n| 界界 | x |", &theme);

        assert_eq!(
            lines
                .iter()
                .map(StyledLine::written_text)
                .collect::<Vec<_>>(),
            [
                "┌──────┬───┐",
                "│ A    │ B │",
                "├──────┼───┤",
                "│ 界界 │ x │",
                "└──────┴───┘",
            ]
        );
        assert!(lines.iter().all(|line| line.width() == 12));
    }

    #[test]
    fn table_cells_preserve_inline_styles_under_header_emphasis() {
        let theme = Theme::system();
        let lines = render(
            "| **Name** | Detail |\n| --- | --- |\n| **bold** | [link](https://example.test) |",
            &theme,
        );

        let span = |text| {
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == text)
                .unwrap_or_else(|| panic!("missing table span {text:?}"))
        };
        assert!(span("Name").style.add_modifier.contains(Modifier::BOLD));
        assert!(span("bold").style.add_modifier.contains(Modifier::BOLD));
        assert!(
            span("link")
                .style
                .add_modifier
                .contains(Modifier::UNDERLINED)
        );
        assert!(span(" (https://example.test)").chrome);
    }

    #[test]
    fn bare_urls_link_whole_in_prose_tables_and_code() {
        let theme = Theme::system();
        let url = "https://example.test/a_b*c?x=1&y=2";
        let lines = super::render(
            "Open https://example.test/a_b*c?x=1&amp;y=2.\n\n\
             | site |\n| --- |\n| https://example.test/a_b*c?x=1&amp;y=2 |\n\n\
             ```\ncurl https://example.test/a_b*c?x=1&y=2\n```",
            &theme,
            80,
        );
        let linked = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .filter(|span| span.target.as_deref() == Some(url))
                    .map(|span| span.content.as_str())
                    .collect::<String>()
            })
            .filter(|linked| !linked.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(linked, [url, url, url], "{:?}", line_texts(&lines));
    }

    #[test]
    fn links_paint_the_label_and_destination_with_link_emphasis() {
        let theme = Theme::system();

        let lines = render("[Shaman](https://example.test)", &theme);

        assert_eq!(
            lines,
            vec![StyledLine::from(vec![
                StyledSpan::text("Shaman", theme.markdown.link_text),
                StyledSpan::chrome(" (https://example.test)", theme.markdown.link),
            ])]
        );
        assert!(!lines[0].spans[0].chrome);
        assert!(lines[0].spans[1].chrome);
        assert!(
            lines[0]
                .spans
                .iter()
                .all(|span| span.style.add_modifier.contains(Modifier::UNDERLINED))
        );
    }

    #[test]
    fn inline_autolink_and_reference_links_share_the_link_roles() {
        let mut theme = Theme::system();
        theme.markdown.link_text = Style::default().fg(Color::Indexed(121));
        theme.markdown.link = Style::default().fg(Color::Indexed(122));
        let lines = render(
            "[inline](https://inline.test) <https://auto.test> [reference][target]\n\n[target]: https://reference.test",
            &theme,
        );

        for label in ["inline", "https://auto.test", "reference"] {
            let span = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == label)
                .unwrap_or_else(|| panic!("missing link label {label:?}"));
            assert_eq!(span.style, theme.markdown.link_text, "{label}");
            assert!(!span.chrome, "{label}");
        }
        for destination in [
            " (https://inline.test)",
            " (https://auto.test)",
            " (https://reference.test)",
        ] {
            let span = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == destination)
                .unwrap_or_else(|| panic!("missing link destination {destination:?}"));
            assert_eq!(span.style, theme.markdown.link, "{destination}");
            assert!(span.chrome, "{destination}");
        }
    }

    #[test]
    fn images_paint_an_explicit_chrome_wrapper_with_distinct_roles() {
        let mut theme = Theme::system();
        theme.markdown.image_text = Style::default().fg(Color::Indexed(131));
        theme.markdown.image = Style::default().fg(Color::Indexed(132));

        let lines = render("![alt text](https://image.test)", &theme);

        assert_eq!(
            lines,
            vec![StyledLine::from(vec![
                StyledSpan::chrome("[image: ", theme.markdown.image),
                StyledSpan::text("alt text", theme.markdown.image_text),
                StyledSpan::chrome("]", theme.markdown.image),
                StyledSpan::chrome(" (https://image.test)", theme.markdown.image),
            ])]
        );
    }

    #[test]
    fn image_chrome_and_text_inherit_outer_inline_modifiers() {
        let theme = Theme::system();
        let lines = render("**![alt](https://image.test)**", &theme);

        assert_eq!(
            lines[0]
                .spans
                .iter()
                .map(|span| (span.content.as_str(), span.chrome))
                .collect::<Vec<_>>(),
            [
                ("[image: ", true),
                ("alt", false),
                ("]", true),
                (" (https://image.test)", true),
            ]
        );
        assert!(lines[0].spans.iter().all(|span| {
            span.style.add_modifier.contains(Modifier::BOLD)
                && span.style.fg
                    == if span.content == "alt" {
                        theme.markdown.image_text.fg
                    } else {
                        theme.markdown.image.fg
                    }
        }));
    }

    #[test]
    fn an_issues_images_are_links_named_by_their_words_or_their_file() {
        let theme = Theme::system();
        let lines = super::render_web_markdown(
            "![The menu](https://github.com/user-attachments/assets/menu.png) and \
             <img width=\"90\" alt=\"\" src=\"https://github.com/user-attachments/assets/9f.png?raw=1\" />\n\n\
             ![](/relative.png) [mail](mailto:a@b.test) [page](https://b.test)",
            &theme,
            200,
        );
        assert_eq!(
            line_texts(&lines)[..3],
            [
                "[image: The menu ↗] and [image: 9f.png ↗]",
                "",
                "[image: relative.png ↗] (/relative.png) mail page",
            ]
        );
        let targets = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| Some((span.content.trim(), span.target.as_deref()?)))
            .collect::<Vec<_>>();
        assert!(targets.contains(&(
            "The menu",
            "https://github.com/user-attachments/assets/menu.png"
        )));
        assert!(targets.contains(&(
            "9f.png",
            "https://github.com/user-attachments/assets/9f.png?raw=1"
        )));
        assert!(targets.contains(&("page", "https://b.test")));
        assert!(
            !targets
                .iter()
                .any(|(_, target)| target.starts_with("mailto") || target.contains("relative")),
            "only a web page is followed: {targets:?}"
        );
    }

    #[test]
    fn an_image_with_empty_alt_text_keeps_a_complete_visual_placeholder() {
        let theme = Theme::system();
        let lines = render("![](https://image.test)", &theme);

        assert_eq!(line_texts(&lines), ["[image: ] (https://image.test)"]);
        assert!(lines[0].spans.iter().all(|span| span.chrome));
    }

    #[test]
    fn optional_markdown_roles_paint_their_semantic_surfaces() {
        let mut theme = Theme::system();
        theme.markdown.text = Style::default().fg(Color::Indexed(101));
        theme.markdown.link_text = Style::default().fg(Color::Indexed(102));
        theme.markdown.link = Style::default().fg(Color::Indexed(103));
        theme.markdown.image_text = Style::default().fg(Color::Indexed(104));
        theme.markdown.image = Style::default().fg(Color::Indexed(105));
        theme.markdown.block_quote = Style::default().fg(Color::Indexed(106));
        theme.markdown.list_marker = Style::default().fg(Color::Indexed(107));
        theme.markdown.list_enumeration = Style::default().fg(Color::Indexed(108));
        theme.markdown.rule = Style::default().fg(Color::Indexed(109));

        let markdown = "body [label](https://link.test) ![alt](https://image.test)\n\n> quote\n\n- bullet\n\n1. ordinal\n\n---";
        let lines = render(markdown, &theme);
        let span = |content| {
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == content)
                .unwrap_or_else(|| panic!("missing span {content:?}"))
        };

        assert_eq!(span("body ").style, theme.markdown.text);
        assert_eq!(span("label").style, theme.markdown.link_text);
        assert_eq!(span(" (https://link.test)").style, theme.markdown.link);
        assert_eq!(span("alt").style, theme.markdown.image_text);
        assert_eq!(span(" (https://image.test)").style, theme.markdown.image);
        assert_eq!(span("│ ").style, theme.markdown.block_quote);
        assert_eq!(span("• ").style, theme.markdown.list_marker);
        assert_eq!(span("1. ").style, theme.markdown.list_enumeration);
        let rule = "─".repeat(80);
        assert_eq!(span(&rule).style, theme.markdown.rule);

        let reasoning = render_reasoning(markdown, &theme);
        assert!(
            reasoning
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.style.fg == theme.text.subdued.fg),
            "every Markdown role follows reasoning's subdued posture"
        );
    }

    #[test]
    fn horizontal_rules_fill_each_available_width_as_rule_chrome() {
        let theme = Theme::system();

        for width in [9, 23] {
            let lines = super::render("---", &theme, width);

            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0].width(), usize::from(width));
            assert_eq!(lines[0].spans[0].content, "─".repeat(usize::from(width)));
            assert_eq!(lines[0].spans[0].style, theme.markdown.rule);
            assert!(lines[0].spans[0].chrome);
            assert!(lines[0].spans[0].source.is_some());
        }
    }

    #[test]
    fn horizontal_rules_reserve_nested_quote_and_list_prefixes() {
        let theme = Theme::system();
        let lines = super::render("> - before\n>\n>   ---", &theme, 17);
        let rule = lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.content.contains('─')))
            .expect("nested rule is painted");

        assert_eq!(rule.width(), 17);
        assert_eq!(rule.spans[0].content, "│ ");
        assert_eq!(rule.spans[1].content, "  ");
        assert_eq!(rule.spans[2].content, "─".repeat(13));
    }

    #[test]
    fn horizontal_rules_handle_zero_and_one_cell_content_widths() {
        let theme = Theme::system();

        assert!(super::render("---", &theme, 0).is_empty());
        let one_cell = super::render("---", &theme, 1);
        assert_eq!(line_texts(&one_cell), ["─"]);
        assert!(one_cell[0].spans[0].chrome);
    }

    #[test]
    fn reasoning_rules_fill_width_in_the_subdued_style() {
        let theme = Theme::system();
        let lines = super::render_reasoning("---", &theme, 19);

        assert_eq!(lines[0].width(), 19);
        assert_eq!(lines[0].spans[0].style, theme.text.subdued);
        assert!(lines[0].spans[0].chrome);
    }

    #[test]
    fn inline_emphasis_paints_italic_and_bold_modifiers() {
        let theme = Theme::system();
        let italic = theme.markdown.text.patch(theme.markdown.emphasis);
        let bold = theme.markdown.text.patch(theme.markdown.strong);

        let lines = render("plain *soft* and **strong**", &theme);

        assert_eq!(
            lines,
            vec![StyledLine::from(vec![
                StyledSpan::text("plain ", theme.markdown.text),
                StyledSpan::text("soft", italic),
                StyledSpan::text(" and ", theme.markdown.text),
                StyledSpan::text("strong", bold),
            ])]
        );
        assert!(
            lines[0].spans[1]
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        assert!(
            lines[0].spans[3]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(lines[0].spans.iter().all(|span| !span.chrome));
    }

    #[test]
    fn strikethrough_patches_crossed_out_onto_nested_inline_styles() {
        let theme = Theme::system();

        let lines = render(
            "plain ~~gone **bold** `code` [link](https://example.test)~~",
            &theme,
        );
        let gone = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "gone ")
            .expect("struck prose is painted without its delimiters");
        let bold = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "bold")
            .expect("nested strong prose remains its own span");
        let code = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "code")
            .expect("nested inline code remains its own span");
        let link = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "link")
            .expect("nested link label remains its own span");
        let destination = lines[0]
            .spans
            .iter()
            .find(|span| span.content.contains("https://example.test"))
            .expect("nested link destination remains visible chrome");

        assert!(gone.style.add_modifier.contains(Modifier::CROSSED_OUT));
        assert!(bold.style.add_modifier.contains(Modifier::CROSSED_OUT));
        assert!(bold.style.add_modifier.contains(Modifier::BOLD));
        assert!(code.style.add_modifier.contains(Modifier::CROSSED_OUT));
        assert_eq!(code.style.fg, theme.markdown.inline_code.fg);
        assert!(link.style.add_modifier.contains(Modifier::CROSSED_OUT));
        assert_eq!(link.style.fg, theme.markdown.link_text.fg);
        assert!(
            destination
                .style
                .add_modifier
                .contains(Modifier::CROSSED_OUT)
        );
    }

    #[test]
    fn markdown_structure_sets_the_continuation_indent_when_wrapped() {
        let theme = Theme::system();
        let cases = [
            (
                "- first item that wraps onto another row",
                0,
                vec![
                    (0, "• first item that".to_owned()),
                    (2, "  wraps onto another".to_owned()),
                    (2, "  row".to_owned()),
                ],
            ),
            (
                "> quoted words that wrap onto another row",
                0,
                vec![
                    (0, "│ quoted words that".to_owned()),
                    (2, "│ wrap onto another".to_owned()),
                    (2, "│ row".to_owned()),
                ],
            ),
            (
                "> > nested quoted words that wrap onto another row",
                0,
                vec![
                    (0, "│ │ nested quoted".to_owned()),
                    (4, "│ │ words that wrap".to_owned()),
                    (4, "│ │ onto another row".to_owned()),
                ],
            ),
        ];

        for (markdown, line_index, expected) in cases {
            let lines = super::render(markdown, &theme, 20);
            let rows = StyledLayout::new(&lines[line_index], 20)
                .rows()
                .iter()
                .map(|row| {
                    (
                        row.indent,
                        row.line
                            .spans
                            .iter()
                            .map(|span| span.content.as_ref())
                            .collect::<String>()
                            .trim_end()
                            .to_owned(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(rows, expected, "wrap changed for {markdown:?}");
        }
    }

    #[test]
    fn harmless_inline_html_projects_to_markdown_paint() {
        let theme = Theme::system();
        let lines = render(
            "one<br>two <b>bold</b> <i>soft</i> <code>code</code> <kbd>key</kbd> <a href='https://example.test/?q=R&D=*stars*;&amp;b=2'>site</a> <img alt=\"map &amp; key\" src='map.png'> <code><b>still</b></code>",
            &theme,
        );

        assert_eq!(
            line_texts(&lines),
            [
                "one",
                "two bold soft code key site (https://example.test/?q=R&D=*stars*;&b=2) [image: map & key] (map.png) still"
            ]
        );
        let spans = lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        assert!(
            spans
                .iter()
                .find(|span| span.content == "bold")
                .unwrap()
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            spans
                .iter()
                .find(|span| span.content == "soft")
                .unwrap()
                .style
                .add_modifier
                .contains(Modifier::ITALIC)
        );
        for content in ["code", "key", "still"] {
            assert_eq!(
                spans
                    .iter()
                    .find(|span| span.content == content)
                    .unwrap()
                    .style
                    .fg,
                theme.markdown.inline_code.fg
            );
        }
    }

    #[test]
    fn html_blocks_keep_inner_text_and_malformed_tags_do_not_unbalance_paint() {
        let theme = Theme::system();
        let lines = render(
            "<details><summary>x &amp; y &copy;</summary>body R&D with *stars*; and `ticks`;</details>\n\n<b>bold\n\nplain <b open",
            &theme,
        );

        assert_eq!(
            line_texts(&lines),
            [
                "x & y ©body R&D with *stars*; and `ticks`;",
                "",
                "bold",
                "",
                "plain <b open"
            ]
        );
        assert!(
            lines[2].spans[0]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert_eq!(lines.last().unwrap().spans[0].style, theme.markdown.text);
    }

    #[test]
    fn html_blocks_preserve_comparison_text_that_only_looks_like_a_tag() {
        let theme = Theme::system();
        let lines = super::render(
            "<details open class='example'>a < b and c > d; x < 2 and it's <b>bold</b></details>",
            &theme,
            80,
        );

        assert_eq!(line_texts(&lines), ["a < b and c > d; x < 2 and it's bold"]);
        let spans = lines
            .iter()
            .flat_map(|line| &line.spans)
            .collect::<Vec<_>>();
        assert_eq!(spans[0].style, theme.markdown.text);
        assert!(
            spans
                .iter()
                .find(|span| span.content == "bold")
                .unwrap()
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );

        let document = lines[0].markdown.clone().unwrap();
        let ranges = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            document.copy(&ranges, true, TextSelectionPlainText::Markdown),
            crate::tui::ClipboardContent {
                text: "a < b and c > d; x < 2 and it's bold".into(),
                html: Some(
                    "<p>a &lt; b and c &gt; d; x &lt; 2 and it's <strong>bold</strong></p>\n"
                        .into(),
                ),
            }
        );
    }

    #[test]
    fn html_code_and_kbd_keep_footnote_syntax_literal_and_atomic() {
        let theme = Theme::system();
        let source = "See <code>x[^n]y</code> and <kbd>k[^n]z</kbd>.\n\n[^n]: note";
        let lines = super::render(source, &theme, 80);

        assert_eq!(line_texts(&lines)[0], "See x[^n]y and k[^n]z.");
        for content in ["x[^n]y", "k[^n]z"] {
            let span = lines
                .iter()
                .flat_map(|line| &line.spans)
                .find(|span| span.content == content)
                .unwrap();
            assert_eq!(span.style.fg, theme.markdown.inline_code.fg);
        }

        let document = lines[0].markdown.clone().unwrap();
        let ranges = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            document.copy(&ranges, true, TextSelectionPlainText::Markdown),
            crate::tui::ClipboardContent {
                text: "See `x[^n]y` and `k[^n]z`.\n\n[^n]: note".into(),
                html: Some(
                    "<p>See <code>x[^n]y</code> and <code>k[^n]z</code>.</p>\n<div class=\"footnote-definition\" id=\"n\"><sup class=\"footnote-definition-label\">1</sup>\n<p>note</p>\n</div>\n"
                        .into(),
                ),
            }
        );
    }

    #[test]
    fn footnotes_use_authored_numbers_and_move_definitions_after_a_rule() {
        let theme = Theme::system();
        let markdown = "Body[^later] then[^first].\n\n[^first]: first\n\n[^later]: later\n\n    9) nested\n\n1) main";
        let lines = render(markdown, &theme);
        let text = line_texts(&lines);

        assert_eq!(text[0], "Body[2] then[1].");
        let rule = text
            .iter()
            .position(|line| !line.is_empty() && line.chars().all(|c| c == '─'))
            .unwrap();
        assert!(text[rule + 1].starts_with("  [1] first"), "{text:?}");
        assert!(text.iter().any(|line| line.contains("9) nested")));
        assert_eq!(text[2], "1) main");
        let reference = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "[2]")
            .unwrap();
        assert_eq!(reference.style, theme.text.subdued);

        let reasoning = render_reasoning(markdown, &theme);
        assert!(
            reasoning
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.style.fg == theme.text.subdued.fg)
        );
    }

    #[test]
    fn html_and_footnotes_copy_as_safe_markdown_structure() {
        let lines = super::render(
            "[^note]: foot <kbd>key</kbd>\n\nSee <strong>bold</strong> <a href='https://example.test/?x=1&amp;y=2'>there</a>[^note]. <img alt='plot' src='https://example.test/p.png'>",
            &Theme::system(),
            80,
        );
        let document = lines[0].markdown.clone().unwrap();
        let ranges = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect::<Vec<_>>();
        let copied = document.copy(&ranges, true, TextSelectionPlainText::Markdown);

        assert_eq!(
            copied.text,
            "See **bold** [there](https://example.test/?x=1&amp;y=2)[^note]. ![plot](https://example.test/p.png)\n\n[^note]: foot `key`"
        );
        let html = copied.html.unwrap();
        assert!(html.contains("<strong>bold</strong>"));
        assert!(html.contains("href=\"https://example.test/?x=1&amp;y=2\""));
        assert!(html.contains("<code>key</code>"));
        assert!(html.contains("href=\"https://example.test/p.png\""));
    }

    #[test]
    fn disabled_markdown_extensions_stay_literal_while_html_super_subscripts_keep_text() {
        let lines = render(
            "$x^2$ and ^raised^, <sup>high</sup>/<sub>low</sub>",
            &Theme::system(),
        );

        assert_eq!(line_texts(&lines), ["$x^2$ and ^raised^, high/low"]);
    }

    /// What selecting the first `wanted` painted in `source` copies.
    fn copied(
        source: &str,
        wanted: &str,
        plain_text: TextSelectionPlainText,
    ) -> crate::tui::ClipboardContent {
        let lines = super::render(source, &Theme::system(), 80);
        let painted = lines
            .iter()
            .flat_map(|line| &line.spans)
            .map(|span| span.content.as_str())
            .collect::<String>();
        let start = painted.find(wanted).expect("the words are painted");
        let end = start + wanted.len();
        let mut offset = 0;
        let mut ranges = Vec::new();
        for span in lines.iter().flat_map(|line| &line.spans) {
            let (from, to) = (offset, offset + span.content.len());
            offset = to;
            if let Some(source) = &span.source
                && start.max(from) < end.min(to)
            {
                ranges.push(source.slice(start.max(from) - from..end.min(to) - from));
            }
        }
        lines
            .iter()
            .find_map(|line| line.markdown.clone())
            .unwrap()
            .copy(&ranges, true, plain_text)
    }

    #[test]
    fn inside_one_block_both_plain_text_forms_copy_the_words_alone() {
        for (source, wanted, text, html) in [
            ("Run `word` now", "word", "word", None),
            ("Run `cargo test --all` now", "test", "test", None),
            ("Run `word` now", "now", "now", None),
            ("A **really bold** word", "bold", "bold", None),
            ("An *airy* word", "airy", "airy", None),
            ("Set foo_bar here", "foo_bar", "foo_bar", None),
            ("Fixes #123 today", "#123", "#123", None),
            ("when a < b holds", "a < b", "a < b", None),
            ("use --flag here", "--flag", "--flag", None),
            ("# My Title", "Title", "Title", None),
            ("- first\n- second item", "second", "second", None),
            ("- [x] done item", "done", "done", None),
            ("> quoted words", "words", "words", None),
            ("| a | b |\n| - | - |\n| c | two |", "two", "two", None),
            ("| a | b |\n| - | - |\n| c | d |", "b", "b", None),
            ("```rust\nlet alpha = 1;\n```", "alpha", "alpha", None),
            (
                "Run `cargo test` then **stop** now.",
                "Run cargo test then stop now.",
                "Run cargo test then stop now.",
                Some("<p>Run <code>cargo test</code> then <strong>stop</strong> now.</p>\n"),
            ),
            (
                "See [the site](https://example.test/a) now",
                "the site",
                "the site",
                Some("<p><a href=\"https://example.test/a\">the site</a></p>\n"),
            ),
            (
                "- Run `tool` first",
                "Run tool",
                "Run tool",
                Some("<p>Run <code>tool</code></p>\n"),
            ),
        ] {
            for plain_text in [
                TextSelectionPlainText::Visible,
                TextSelectionPlainText::Markdown,
            ] {
                let content = copied(source, wanted, plain_text);
                assert_eq!(content.text, text, "{source}");
                assert_eq!(content.html.as_deref(), html, "{source}");
            }
        }
    }

    #[test]
    fn across_blocks_the_setting_chooses_visible_words_or_markdown() {
        let source = "# Title\n\nSet foo_bar and `code`\n\n- one\n- [x] two\n  - nested\n\n3. third\n4. fourth\n\n> quoted\n\n```rust\nlet a = 1;\n```\n\nlast";
        let visible = copied(source, "Title", TextSelectionPlainText::Visible);
        assert_eq!(visible.text, "Title");
        let lines = super::render(source, &Theme::system(), 80);
        let ranges = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect::<Vec<_>>();
        let document = lines[0].markdown.clone().unwrap();
        let visible = document.copy(&ranges, true, TextSelectionPlainText::Visible);
        let markdown = document.copy(&ranges, true, TextSelectionPlainText::Markdown);

        assert_eq!(
            visible.text,
            "Title\n\nSet foo_bar and code\n\none\n[x] two\n  nested\n\n3. third\n4. fourth\n\nquoted\n\nlet a = 1;\n\nlast"
        );
        assert_eq!(
            markdown.text,
            "# Title\n\nSet foo_bar and `code`\n\n- one\n- [x] two\n  - nested\n\n3. third\n4. fourth\n\n> quoted\n\n```rust\nlet a = 1;\n```\n\nlast"
        );
        assert_eq!(visible.html, markdown.html);
        assert!(visible.html.unwrap().contains("<h1>Title</h1>"));
    }

    #[test]
    fn a_selected_footnote_definition_keeps_its_number_among_visible_words() {
        let source = "See this[^note].\n\n[^note]: the note";
        let lines = super::render(source, &Theme::system(), 80);
        let ranges = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            lines[0]
                .markdown
                .clone()
                .unwrap()
                .copy(&ranges, true, TextSelectionPlainText::Visible)
                .text,
            "See this[1].\n\n[1] the note"
        );
    }

    #[test]
    fn selected_rule_round_trips_as_markdown() {
        let lines = super::render("---", &Theme::system(), 80);
        let document = lines[0]
            .markdown
            .clone()
            .expect("rendered Markdown carries its copy document");
        let ranges = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect::<Vec<_>>();

        assert_eq!(
            document.copy(&ranges, true, TextSelectionPlainText::Markdown),
            crate::tui::ClipboardContent {
                text: "---".into(),
                html: Some("<hr />\n".into()),
            }
        );
    }

    #[test]
    fn streaming_fences_keep_their_colors_when_closed() {
        let theme = Theme::system();
        for fence in ["```", "~~~"] {
            let mut message = format!("Example:\n\n{fence}rust\n");
            for delta in ["let", " name = ", "\"hello\";", "\n// note", "\n"] {
                message.push_str(delta);
                let answer = render(&message, &theme);
                assert!(answer.iter().flat_map(|line| &line.spans).any(|span| {
                    span.content == "let"
                        && span.style == theme.syntax.keyword.add_modifier(Modifier::ITALIC)
                }));
                let reasoning = render_reasoning(&message, &theme);
                let code_style = theme
                    .text
                    .subdued
                    .add_modifier(theme.markdown.code_block.add_modifier);
                assert!(
                    reasoning
                        .iter()
                        .flat_map(|line| &line.spans)
                        .any(|span| { span.content.contains("let") && span.style == code_style })
                );
                assert!(!reasoning.iter().flat_map(|line| &line.spans).any(|span| {
                    span.style == theme.syntax.keyword.add_modifier(Modifier::ITALIC)
                }));
                assert_eq!(
                    reasoning
                        .iter()
                        .flat_map(|line| &line.spans)
                        .find(|span| span.content == "rust")
                        .unwrap()
                        .style,
                    theme.text.subdued
                );

                let separator = if message.ends_with('\n') { "" } else { "\n" };
                let closed = format!("{message}{separator}{fence}");
                assert_eq!(answer, render(&closed, &theme));
                assert_eq!(reasoning, render_reasoning(&closed, &theme));
            }
        }
    }

    #[test]
    fn oversized_code_blocks_fall_back_at_the_byte_boundary() {
        let theme = Theme::system();
        for bytes in [32_767, 32_768, 32_769] {
            // Multibyte padding distinguishes a byte limit from a character limit.
            let mut content = "let n = 42;\n//".to_owned();
            content.push_str(&"é".repeat((bytes - content.len() - 1) / 2));
            content.push_str(&" ".repeat(bytes - content.len() - 1));
            content.push('\n');
            let lines = render(&format!("```rust\n{content}```"), &theme);
            if bytes > 32_768 {
                let mut flat = render(&format!("```unknown\n{content}```"), &theme);
                flat[0] = StyledLine::chrome("rust", theme.text.subdued);
                assert_eq!(lines, flat);
            } else {
                assert!(
                    lines[1].spans.iter().any(|span| {
                        span.content == "let"
                            && span.style == theme.syntax.keyword.add_modifier(Modifier::ITALIC)
                    }),
                    "{bytes} bytes should be highlighted"
                );
            }
        }
    }

    #[test]
    fn reasoning_code_blocks_keep_the_same_markdown_copy_source() {
        let source = "Example\n\n```rust\nlet answer = 42;\n```";
        for render in [super::render, super::render_reasoning] {
            let lines = render(source, &Theme::system(), 80);
            let document = lines[0].markdown.clone().unwrap();
            let ranges = lines
                .iter()
                .flat_map(|line| &line.spans)
                .filter_map(|span| span.source.clone())
                .collect::<Vec<_>>();

            assert_eq!(
                document
                    .copy(&ranges, true, TextSelectionPlainText::Markdown)
                    .text,
                source
            );
        }
    }

    #[test]
    fn fence_snippets_use_their_grammar() {
        let theme = Theme::system();
        for (language, content, token, style) in [
            (
                "typescript",
                "interface Widget { name: string; }",
                "Widget",
                theme.syntax.r#type.add_modifier(Modifier::BOLD),
            ),
            (
                "python",
                "def greet():\n    return \"hello\"",
                "return",
                theme.syntax.keyword.add_modifier(Modifier::ITALIC),
            ),
            (
                "sh",
                "if true; then echo \"hello\"; fi",
                "if",
                theme.syntax.keyword.add_modifier(Modifier::ITALIC),
            ),
            (
                "toml",
                "[package]\nname = \"hello\"",
                "hello",
                theme.syntax.string,
            ),
            (
                "json",
                "{\"name\": \"hello\", \"count\": 42}",
                "42",
                theme.syntax.number,
            ),
        ] {
            let lines = render(&format!("```{language}\n{content}\n```"), &theme);
            assert!(
                lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| span.content.contains(token) && span.style == style),
                "{language}: {lines:?}"
            );
        }
    }

    #[test]
    fn unnamed_and_unknown_fences_keep_flat_output_and_inline_code_is_unchanged() {
        let theme = Theme::system();
        for info in ["", "not-a-language"] {
            for (render, style) in [
                (
                    render as fn(&str, &Theme) -> Vec<StyledLine>,
                    theme.markdown.code_block,
                ),
                (render_reasoning, theme.text.subdued),
            ] {
                let mut expected = Vec::new();
                if !info.is_empty() {
                    expected.push(StyledLine::chrome(info, theme.text.subdued));
                }
                expected.extend([
                    StyledLine::text("let n = 42;", style),
                    StyledLine::default(),
                    StyledLine::text("  # still literal", style),
                ]);
                assert_eq!(
                    render(
                        &format!("```{info}\nlet n = 42;\n\n  # still literal\n```"),
                        &theme
                    ),
                    expected
                );
            }
        }
        assert_eq!(
            render("`let n = 42;`", &theme),
            vec![StyledLine::text("let n = 42;", theme.markdown.inline_code)]
        );
    }

    #[test]
    fn multiline_grammar_state_and_unicode_content_survive_projection() {
        let theme = Theme::system();
        let lines = render(
            "```rust\n/* start\nstill 注釈 */\nlet café = \"☕\";\n```",
            &theme,
        );
        assert!(
            lines[2]
                .spans
                .iter()
                .any(|span| span.content.contains("still 注釈")
                    && span.style == theme.syntax.comment.add_modifier(Modifier::ITALIC))
        );
        assert_eq!(
            lines[3]
                .spans
                .iter()
                .map(|span| span.content.as_str())
                .collect::<String>(),
            "let café = \"☕\";"
        );
    }

    #[test]
    fn jsx_fences_paint_tags_attributes_and_expressions() {
        let theme = Theme::system();
        for info in ["jsx", "javascriptreact"] {
            let lines = render(
                &format!("```{info}\nconst view = <div title=\"hello\">{{1 + 2}}</div>;\n```"),
                &theme,
            );
            for (token, style) in [
                ("div", theme.feedback.error),
                ("title", theme.feedback.warning),
                ("hello", theme.syntax.string),
                ("1", theme.syntax.number),
            ] {
                assert!(
                    lines
                        .iter()
                        .flat_map(|line| &line.spans)
                        .any(|span| { span.content.contains(token) && span.style == style }),
                    "missing {token:?} highlighting for {info:?}: {lines:?}"
                );
            }
        }
    }

    #[test]
    fn csharp_fence_paints_keywords() {
        let theme = Theme::system();
        for info in ["csharp", "CSharp title=demo", "cs", "c#"] {
            let lines = render(&format!("```{info}\npublic class Widget {{}}\n```"), &theme);
            assert!(
                lines.iter().flat_map(|line| &line.spans).any(|span| {
                    span.content.contains("public")
                        && span.style == theme.syntax.keyword.add_modifier(Modifier::ITALIC)
                }),
                "C# keyword should be highlighted for {info:?}: {lines:?}"
            );
        }
    }

    #[test]
    fn rust_fence_paints_keywords_strings_comments_and_types() {
        let theme = Theme::system();
        let lines = render(
            "```rust\nstruct Widget;\nlet name = \"hello\"; // note\n```",
            &theme,
        );
        let spans: Vec<_> = lines.iter().flat_map(|line| &line.spans).collect();
        for (text, style) in [
            (
                "struct",
                theme.syntax.keyword.add_modifier(Modifier::ITALIC),
            ),
            ("Widget", theme.syntax.r#type.add_modifier(Modifier::BOLD)),
            ("hello", theme.syntax.string),
            ("//", theme.syntax.comment.add_modifier(Modifier::ITALIC)),
        ] {
            assert!(
                spans
                    .iter()
                    .any(|span| span.content.contains(text) && span.style == style),
                "missing {text:?} with {style:?}: {spans:?}"
            );
        }
        assert_eq!(lines[0], StyledLine::chrome("rust", theme.text.subdued));
    }

    #[test]
    fn supported_hyperlinks_hide_destination_chrome_and_keep_a_safe_target() {
        let theme = Theme::system();
        let supported = super::render_with_hyperlinks(
            "Read [the guide]( https://example.test/guide ).",
            &theme,
            80,
            true,
        );
        let fallback = super::render_with_hyperlinks(
            "Read [the guide]( https://example.test/guide ).",
            &theme,
            80,
            false,
        );

        assert_eq!(line_texts(&supported), ["Read the guide."]);
        assert_eq!(
            line_texts(&fallback),
            ["Read the guide (https://example.test/guide)."]
        );
        let target = supported[0]
            .spans
            .iter()
            .find(|span| span.content == "the guide")
            .and_then(|span| span.target.as_deref());
        assert_eq!(target, Some("https://example.test/guide"));
    }

    #[test]
    fn unsafe_decoded_destination_stays_visible_without_a_target() {
        let theme = Theme::system();
        let lines = super::render_with_hyperlinks(
            "[label](https://example.test/a&#27;bad)",
            &theme,
            80,
            true,
        );
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.target.is_none())
        );
        assert!(line_texts(&lines)[0].contains("https://example.test/abad"));
    }

    #[test]
    fn reasoning_links_use_the_same_capability_without_losing_subdued_style() {
        let theme = Theme::system();
        let lines = super::render_reasoning_with_hyperlinks(
            "[guide](https://example.test/path)",
            &theme,
            80,
            true,
        );
        assert_eq!(line_texts(&lines), ["guide"]);
        let span = lines[0]
            .spans
            .iter()
            .find(|span| span.content == "guide")
            .unwrap();
        assert_eq!(span.target.as_deref(), Some("https://example.test/path"));
        assert_eq!(span.style.fg, theme.text.subdued.fg);
    }

    #[test]
    fn relative_links_keep_visible_chrome_without_an_invented_process_base() {
        let theme = Theme::system();
        let lines = super::render_with_hyperlinks("[guide](guide.md)", &theme, 80, true);
        assert_eq!(line_texts(&lines), ["guide (guide.md)"]);
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.target.is_none())
        );
    }

    #[test]
    fn a_linked_image_uses_the_outer_anchor_as_its_actionable_target() {
        let theme = Theme::system();
        let lines = super::render_with_hyperlinks(
            "[![alt](image.png)](https://example.test/page)",
            &theme,
            80,
            true,
        );
        assert_eq!(line_texts(&lines), ["[image: alt] (image.png)"]);
        assert!(
            lines[0]
                .spans
                .iter()
                .filter(|span| span.content.contains("image:") || span.content == "alt")
                .all(|span| span.target.as_deref() == Some("https://example.test/page"))
        );
    }

    #[test]
    fn incomplete_mermaid_fence_stays_readable_source_until_closed() {
        let theme = Theme::system();
        let streaming = "```mermaid\nflowchart TD\n  A[Start] --> B[End]";
        let rendered = super::render_with_diagrams(streaming, &theme, 80, false, None);
        let text = line_texts(&rendered.lines).join("\n");
        assert!(rendered.diagram_toggles.is_empty());
        assert!(text.contains("flowchart TD"));
        assert!(text.contains("A[Start] --> B[End]"));
        assert!(!text.contains("Show source"));

        let complete = format!("{streaming}\n```");
        let rendered = super::render_with_diagrams(&complete, &theme, 80, false, None);
        let text = line_texts(&rendered.lines).join("\n");
        assert_eq!(rendered.diagram_toggles.len(), 1);
        assert!(text.contains("Flowchart · Show source"), "{text}");
        assert!(text.contains("Start") && text.contains("End"), "{text}");
        assert!(!text.contains("A[Start] --> B[End]"), "{text}");
    }

    #[test]
    fn copying_rendered_mermaid_preserves_fenced_markdown_and_omits_controls() {
        let theme = Theme::system();
        let markdown = "Before.\n\n```mermaid\nflowchart TD\n  A[Alpha] --> B[Beta]\n```\n\nAfter.";
        let rendered = super::render_with_diagrams(markdown, &theme, 80, false, None);
        let document = rendered.lines[0].markdown.clone().unwrap();
        let ranges: Vec<_> = rendered
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.source.clone())
            .collect();

        let copied_md = document.copy(&ranges, true, TextSelectionPlainText::Markdown);
        assert_eq!(copied_md.text, markdown);
        assert!(
            copied_md
                .html
                .as_deref()
                .is_some_and(|html| html.contains("language-mermaid"))
        );

        let copied_vis = document.copy(&ranges, true, TextSelectionPlainText::Visible);
        assert!(copied_vis.text.contains("Before."));
        assert!(copied_vis.text.contains("After."));
        assert!(!copied_vis.text.contains("Show source"));
        assert!(!copied_vis.text.contains("```mermaid"));

        // Selecting a partial slice of a rendered diagram line never panics
        // and still preserves the complete fenced Mermaid block in Markdown mode.
        let diagram_line = rendered
            .lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.content.contains("Alpha")))
            .expect("rendered diagram contains node label");
        let partial = diagram_line.slice(0..diagram_line.written_text().len().min(6));
        let partial_ranges: Vec<_> = partial
            .spans
            .iter()
            .filter_map(|span| span.source.clone())
            .collect();
        let copied_alone = document.copy(&partial_ranges, true, TextSelectionPlainText::Markdown);
        assert_eq!(
            copied_alone.text,
            "```mermaid\nflowchart TD\n  A[Alpha] --> B[Beta]\n```"
        );
    }

    #[test]
    fn source_toggle_switches_only_the_selected_diagram_and_preserves_source() {
        let theme = Theme::system();
        let markdown = concat!(
            "```mermaid\nflowchart TD\n  A[One] --> B[Two]\n```\n\n",
            "```mermaid\nstateDiagram-v2\n  [*] --> Ready\n```"
        );
        let mut toggled = HashSet::new();
        toggled.insert(0);
        let rendered = super::render_with_diagrams(markdown, &theme, 80, false, Some(&toggled));
        let text = line_texts(&rendered.lines).join("\n");
        assert_eq!(rendered.diagram_toggles.len(), 2);
        assert!(
            text.contains("mermaid · Flowchart · Show diagram"),
            "{text}"
        );
        assert!(text.contains("A[One] --> B[Two]"), "{text}");
        assert!(text.contains("State diagram · Show source"), "{text}");
        assert!(!text.contains("[*] --> Ready"), "{text}");
    }

    #[test]
    fn nested_mermaid_fences_in_blockquotes_and_lists_detect_closure_accurately() {
        let theme = Theme::system();

        // Blockquote-nested Mermaid fence: unclosed stays source, closed renders Unicode.
        let streaming_quote = "> ```mermaid\n> flowchart TD\n>   A[Quoted] --> B[End]";
        let rendered = super::render_with_diagrams(streaming_quote, &theme, 80, false, None);
        let text = line_texts(&rendered.lines).join("\n");
        assert!(rendered.diagram_toggles.is_empty(), "{text}");
        assert!(text.contains("A[Quoted] --> B[End]"), "{text}");
        assert!(!text.contains("Show source"), "{text}");

        let complete_quote = format!("{streaming_quote}\n> ```");
        let rendered = super::render_with_diagrams(&complete_quote, &theme, 80, false, None);
        let text = line_texts(&rendered.lines).join("\n");
        assert_eq!(rendered.diagram_toggles.len(), 1, "{text}");
        assert!(text.contains("Flowchart · Show source"), "{text}");
        assert!(text.contains("Quoted") && text.contains("End"), "{text}");
        assert!(!text.contains("A[Quoted] --> B[End]"), "{text}");

        // List-nested Mermaid fence: unclosed stays source, closed renders Unicode.
        let streaming_list = "- Item:\n\n  ```mermaid\n  flowchart TD\n    A[Listed] --> B[Done]";
        let rendered = super::render_with_diagrams(streaming_list, &theme, 80, false, None);
        let text = line_texts(&rendered.lines).join("\n");
        assert!(rendered.diagram_toggles.is_empty(), "{text}");
        assert!(text.contains("A[Listed] --> B[Done]"), "{text}");
        assert!(!text.contains("Show source"), "{text}");

        let complete_list = format!("{streaming_list}\n  ```");
        let rendered = super::render_with_diagrams(&complete_list, &theme, 80, false, None);
        let text = line_texts(&rendered.lines).join("\n");
        assert_eq!(rendered.diagram_toggles.len(), 1, "{text}");
        assert!(text.contains("Flowchart · Show source"), "{text}");
        assert!(text.contains("Listed") && text.contains("Done"), "{text}");
        assert!(!text.contains("A[Listed] --> B[Done]"), "{text}");
    }

    #[test]
    fn shaman_visual_links_render_clean_labels_without_uri_chrome_or_hyperlink_targets() {
        let theme = Theme::system();
        for hyperlinks in [false, true] {
            let lines = super::render_with_hyperlinks(
                "Compare [Revenue chart](shaman-visual://vis_1) here.",
                &theme,
                80,
                hyperlinks,
            );
            let text = line_texts(&lines).join("\n");
            assert!(text.contains("Compare Revenue chart here."), "{text}");
            assert!(!text.contains("shaman-visual://"), "{text}");
            assert!(
                lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .all(|span| span.target.is_none()),
                "shaman-visual links never produce external hyperlink targets"
            );
        }
    }

    #[test]
    fn mermaid_offset_shifts_diagram_indices_and_show_source_lookup() {
        let theme = Theme::system();
        let show = HashSet::from([1usize]);
        let rendered = super::render_with_diagrams_offset(
            "```mermaid\nstateDiagram-v2\n  [*] --> Ready\n```",
            &theme,
            80,
            false,
            Some(&show),
            1,
        );
        assert_eq!(rendered.mermaid_end, 2);
        assert_eq!(rendered.diagram_toggles.len(), 1);
        assert_eq!(rendered.diagram_toggles[0].index, 1);
        let text = line_texts(&rendered.lines).join("\n");
        assert!(
            text.contains("mermaid · State diagram · Show diagram"),
            "{text}"
        );
    }
}
