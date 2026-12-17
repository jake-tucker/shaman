//! Cuts an agent Message into its blocks, so a conversation's list holds a
//! row for each and a reader's place in a long answer is a line of it.
//!
//! A block is one of Markdown's own top-level blocks, and its Markdown is the
//! Message's own, not written again — except where a completed `mermaid`
//! fenced code block stands inside a list or quotation, which splits that
//! container around each diagram so the diagram crosses as its own block while
//! the surrounding fragments keep their Markdown and only the link definitions
//! each fragment uses. Only a Message's link definitions are carried: each
//! block that uses one has it written after it, or before it where the block
//! defines the label again for itself, so that a block drawn alone reads as it
//! does in the whole.
//!
//! The app draws each block with Foundation's Markdown, so the parser here
//! reads what that reads and no more.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, OffsetIter, Options, Parser, Tag, TagEnd};
use shaman_client_model::mermaid::is_mermaid_info;

use crate::mermaid::{MermaidDiagram, prepare_mermaid_diagram};

/// One top-level block of an agent Message.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AgentBlock {
    /// What the block stands under: its Message's id, and its position in the
    /// Message counted from none, as `message:<uuid>#0`.
    pub id: String,
    pub kind: AgentBlockKind,
    /// Each kind of block inside it, once, in the order they first come: a
    /// list's or a quotation's, which are taken to hold a paragraph and so
    /// never say it.
    pub holds: Vec<AgentBlockKind>,
    /// The block's own Markdown, as the Agent wrote it, with each link
    /// definition of the Message that it uses and that stands outside it. A
    /// paragraph's own begins at a definition written straight above it.
    pub markdown: String,
    /// Finished Mermaid diagram model when this block is a completed `mermaid`
    /// fenced code block (including one extracted from a list or quotation).
    pub diagram: Option<MermaidDiagram>,
}

/// What a block is, by which Swift picks the gap between it and the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum AgentBlockKind {
    /// Prose, and HTML, which is drawn as the words of it.
    Paragraph,
    Heading,
    Code,
    Table,
    Quotation,
    Rule,
    /// A whole list, loose or tight, with all that its items hold.
    List,
}

/// The blocks of the agent Message standing under the id `message`, whose
/// Markdown is `markdown`, in reading order. What holds nothing to read — white
/// space, or link definitions alone — makes none.
///
/// Exported so fake Turn work and unit tests cut Markdown with the same core
/// logic as live Conversations and Turn work.
///
/// More arriving at a Message's end mostly changes its last block or adds one
/// after it, and leaves every block before as it was. It is how Markdown reads
/// that a block before the last may change too, so nothing may hold that only
/// the last does:
///
/// - A tail may come to join the block above it: the last block is withdrawn
///   and the one above grows. `2` after a blank line becomes a list's next
///   item, the `|` a table's row begins with becomes the row, and `<p`, which
///   begins HTML under a paragraph, becomes `<pq`, which goes on with it.
/// - A link definition arriving is written with every block that uses it,
///   wherever each stands, again at each piece of it.
/// - A line that read as a definition may go on as a paragraph, and is then
///   taken from every block it was written with.
#[uniffi::export]
pub fn agent_blocks(message: &str, markdown: &str) -> Vec<AgentBlock> {
    let mut events = Parser::new_ext(markdown, options()).into_offset_iter();
    let mut blocks = Vec::new();
    let mut above = 0;
    while let Some((first, span)) = events.next() {
        let read = read(first, span, markdown, &mut events);
        if read.drawn {
            emit_blocks(message, markdown, above, &read, &mut blocks);
        }
        above = read.lines.end;
    }
    blocks
}

fn emit_blocks(
    message: &str,
    markdown: &str,
    above: usize,
    read: &Read,
    blocks: &mut Vec<AgentBlock>,
) {
    if read.mermaids.is_empty() {
        blocks.push(AgentBlock {
            id: format!("{message}#{}", blocks.len()),
            kind: read.kind,
            holds: read.holds.clone(),
            markdown: written(read, above, markdown),
            diagram: None,
        });
        return;
    }

    if read.kind == AgentBlockKind::Code && read.mermaids.len() == 1 {
        let diagram = prepare_mermaid_diagram(&read.mermaids[0].source);
        blocks.push(AgentBlock {
            id: format!("{message}#{}", blocks.len()),
            kind: read.kind,
            holds: read.holds.clone(),
            markdown: written(read, above, markdown),
            diagram: Some(diagram),
        });
        return;
    }

    // Completed Mermaid fences inside a list or quotation split the container
    // around each diagram so Conversation and Turn work render them natively
    // while keeping surrounding Markdown and reference links intact.
    let mut cursor = read.lines.start;
    for mermaid in &read.mermaids {
        let start = mermaid.lines.start.max(cursor).min(read.lines.end);
        let end = mermaid.lines.end.max(start).min(read.lines.end);
        push_container_fragment(
            message,
            markdown,
            read,
            cursor..start,
            mermaid.indent,
            blocks,
        );
        blocks.push(AgentBlock {
            id: format!("{message}#{}", blocks.len()),
            kind: AgentBlockKind::Code,
            holds: Vec::new(),
            markdown: markdown[start..end].to_owned(),
            diagram: Some(prepare_mermaid_diagram(&mermaid.source)),
        });
        cursor = end;
    }
    let trailing_indent = read.mermaids.last().map_or(0, |m| m.indent);
    push_container_fragment(
        message,
        markdown,
        read,
        cursor..read.lines.end,
        trailing_indent,
        blocks,
    );
}

fn push_container_fragment(
    message: &str,
    markdown: &str,
    read: &Read,
    range: Range<usize>,
    fence_indent: usize,
    blocks: &mut Vec<AgentBlock>,
) {
    if range.start >= range.end {
        return;
    }
    let raw = &markdown[range.clone()];
    let trimmed = trim_container_lines(raw, read.kind);
    if trimmed.is_empty() {
        return;
    }
    let normalized = if read.kind == AgentBlockKind::List && fence_indent > 0 {
        dedent_list_continuation(trimmed, fence_indent)
    } else {
        trimmed.to_owned()
    };

    // Re-parse the fragment with candidate definitions from `read.uses` that
    // stand outside `range` so `drawn`, `holds`, `uses`, and any following
    // sibling blocks (such as `11. Next` after a dedented continuation) are
    // computed accurately by `read`.
    let outside: Vec<&Definition> = read
        .uses
        .iter()
        .filter(|used| !range.contains(&used.at))
        .collect();
    let alone = Parser::new_ext(&normalized, options());
    let (before, after): (Vec<&Definition>, Vec<&Definition>) = outside
        .into_iter()
        .partition(|used| alone.reference_definitions().get(&used.label).is_some());
    let join_defs = |defs: &[&Definition]| {
        defs.iter()
            .map(|def| def.line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let before_str = join_defs(&before);
    let after_str = join_defs(&after);

    let mut scratch = String::new();
    if !before_str.is_empty() {
        scratch.push_str(&before_str);
        scratch.push_str("\n\n");
    }
    let frag_start = scratch.len();
    scratch.push_str(&normalized);
    let frag_end = scratch.len();
    if !after_str.is_empty() {
        scratch.push_str("\n\n");
        scratch.push_str(&after_str);
    }

    let mut events = Parser::new_ext(&scratch, options()).into_offset_iter();
    let mut sub_above = frag_start;
    while let Some((first, span)) = events.next() {
        let sub = self::read(first, span, &scratch, &mut events);
        if sub.lines.end <= frag_start || sub.lines.start >= frag_end {
            continue;
        }
        if sub.drawn {
            blocks.push(AgentBlock {
                id: format!("{message}#{}", blocks.len()),
                kind: sub.kind,
                holds: sub.holds.clone(),
                markdown: written(&sub, sub_above, &scratch),
                diagram: None,
            });
        }
        sub_above = sub.lines.end.max(frag_start);
    }
}

fn trim_container_lines(raw: &str, kind: AgentBlockKind) -> &str {
    let mut start = 0;
    let mut end = raw.len();
    for line in raw.split_inclusive('\n') {
        if is_empty_container_line(line, kind) {
            start += line.len();
        } else {
            break;
        }
    }
    while end > start {
        let slice = &raw[start..end];
        let line_start = slice
            .trim_end_matches(['\n', '\r'])
            .rfind('\n')
            .map_or(0, |idx| idx + 1);
        let last_line = &slice[line_start..];
        if is_empty_container_line(last_line, kind) {
            end = start + line_start;
        } else {
            break;
        }
    }
    raw[start..end].trim_end_matches(['\n', '\r'])
}

fn is_empty_container_line(line: &str, kind: AgentBlockKind) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    kind == AgentBlockKind::Quotation && strip_container_prefix(trimmed).is_empty()
}

/// Dedents leading continuation lines of a split list item so text that stood
/// under an indented item marker (e.g. `10. `) does not turn into a 4-space
/// indented code block when emitted after an extracted Mermaid diagram, while
/// keeping any following unindented sibling item (e.g. `11. Next`) separated
/// as its own list block.
fn dedent_list_continuation(text: &str, indent: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_continuation = true;
    let mut emitted_continuation = false;
    let mut prev_blank = true;
    for (idx, line) in text.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if in_continuation {
            let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
            if line.trim().is_empty() {
                out.push_str(line);
                prev_blank = true;
            } else if leading_spaces >= indent {
                out.push_str(&line[indent..]);
                emitted_continuation = true;
                prev_blank = false;
            } else {
                in_continuation = false;
                if emitted_continuation && !prev_blank {
                    out.push('\n');
                }
                out.push_str(line);
                prev_blank = false;
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

/// What Foundation's Markdown reads beyond CommonMark. It reads no footnotes:
/// one written is a link and its definition.
fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH
}

/// A completed fenced Mermaid code block discovered while reading a top-level
/// block (either top-level itself, or nested inside a list or quotation).
struct CompletedMermaid {
    lines: Range<usize>,
    source: String,
    indent: usize,
}

struct ActiveMermaid {
    span: Range<usize>,
    source: String,
}

/// One top-level block as the parser reads it in its Message.
struct Read {
    kind: AgentBlockKind,
    /// Each kind of block inside it.
    holds: Vec<AgentBlockKind>,
    /// The whole lines it stands on.
    lines: Range<usize>,
    /// Whether anything of it is drawn.
    drawn: bool,
    /// Each link definition it uses, in the order it first uses them.
    uses: Vec<Definition>,
    /// Completed `mermaid` fenced code blocks contained in this block.
    mermaids: Vec<CompletedMermaid>,
}

/// A link definition a block uses.
struct Definition {
    /// Where it stands in the Message.
    at: usize,
    /// Its label as the block writes it.
    label: String,
    /// The definition, on one line of its own.
    line: String,
}

/// Reads the block `first` begins, taking the rest of it from `events`.
fn read(first: Event<'_>, span: Range<usize>, markdown: &str, events: &mut OffsetIter<'_>) -> Read {
    let kind = kind(&first).unwrap_or(AgentBlockKind::Paragraph);
    let mut holds = Vec::new();
    let mut lines = whole_lines(markdown, span.clone());
    let mut drawn = false;
    let mut uses: Vec<Definition> = Vec::new();
    let mut fenced = false;
    let mut active_mermaid: Option<ActiveMermaid> = None;
    let mut mermaids = Vec::new();
    let mut depth = 0_usize;
    let mut next = Some((first, span));
    while let Some((event, span)) = next {
        if depth > 0
            && let Some(kind) = self::kind(&event)
            && !holds.contains(&kind)
        {
            holds.push(kind);
        }
        match event {
            Event::Start(tag) => {
                depth += 1;
                drawn |= matches!(tag, Tag::Image { .. });
                if let Tag::CodeBlock(CodeBlockKind::Fenced(ref info)) = tag {
                    fenced = true;
                    if is_mermaid_info(info) {
                        active_mermaid = Some(ActiveMermaid {
                            span: span.clone(),
                            source: String::new(),
                        });
                    }
                }
                if let Tag::Link { id, .. } | Tag::Image { id, .. } = tag
                    && let Some(definition) = events.reference_definitions().get(&id)
                    && uses.iter().all(|used| used.at != definition.span.start)
                {
                    uses.push(Definition {
                        at: definition.span.start,
                        line: definition_of(&id, &definition.dest, definition.title.as_deref()),
                        label: id.into_string(),
                    });
                }
            }
            Event::End(tag) => {
                depth -= 1;
                if tag == TagEnd::CodeBlock {
                    fenced = false;
                    if let Some(active) = active_mermaid.take() {
                        let raw = &markdown[active.span.clone()];
                        if is_fenced_code_block_closed(raw) {
                            let fence_lines = whole_lines(markdown, active.span);
                            let indent = markdown[fence_lines.start..]
                                .bytes()
                                .take_while(|&b| b == b' ')
                                .count();
                            drawn = true;
                            mermaids.push(CompletedMermaid {
                                lines: fence_lines,
                                source: active.source,
                                indent,
                            });
                        }
                    }
                }
            }
            // A fence's blank lines are drawn, and are its code for as long
            // as it stays open.
            Event::Text(text) if fenced => {
                drawn = true;
                lines.end = lines.end.max(span.end);
                if let Some(active) = active_mermaid.as_mut() {
                    active.source.push_str(&text);
                    active.span.end = active.span.end.max(span.end);
                }
            }
            Event::Text(text) | Event::Code(text) | Event::Html(text) | Event::InlineHtml(text) => {
                drawn |= !text.trim().is_empty();
            }
            Event::Rule => drawn = true,
            _ => {}
        }
        if depth == 0 {
            break;
        }
        next = events.next();
    }
    Read {
        kind,
        holds,
        lines,
        drawn,
        uses,
        mermaids,
    }
}

/// Whether a pulldown-cmark fenced code block slice ends with a matching
/// CommonMark closing fence line (rather than being closed only by EOF while
/// streaming), including fences nested inside blockquotes and lists.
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

/// The kind of block `event` begins or is, where it is one other than a
/// paragraph.
fn kind(event: &Event<'_>) -> Option<AgentBlockKind> {
    match event {
        Event::Start(Tag::Heading { .. }) => Some(AgentBlockKind::Heading),
        Event::Start(Tag::CodeBlock(_)) => Some(AgentBlockKind::Code),
        Event::Start(Tag::Table(_)) => Some(AgentBlockKind::Table),
        Event::Start(Tag::BlockQuote(_)) => Some(AgentBlockKind::Quotation),
        Event::Start(Tag::List(_)) => Some(AgentBlockKind::List),
        Event::Rule => Some(AgentBlockKind::Rule),
        _ => None,
    }
}

/// The Markdown of the block `read`, the lines before it ending at `above`
/// where the last block does.
fn written(read: &Read, above: usize, markdown: &str) -> String {
    let mut lines = read.lines.clone();
    if read.kind == AgentBlockKind::Paragraph {
        lines.start = straight_under(markdown, above..lines.start);
    }
    attach_definitions(&markdown[lines.clone()], &lines, &read.uses)
}

fn attach_definitions(own: &str, lines: &Range<usize>, uses: &[Definition]) -> String {
    let outside = uses
        .iter()
        .filter(|used| !lines.contains(&used.at))
        .collect::<Vec<_>>();
    if outside.is_empty() {
        return own.to_owned();
    }
    // A label's first definition holds, so one the block defines again for
    // itself has to come before it.
    let alone = Parser::new_ext(own, options());
    let (before, after): (Vec<_>, Vec<_>) = outside
        .into_iter()
        .partition(|used| alone.reference_definitions().get(&used.label).is_some());
    let definitions = |used: Vec<&Definition>| {
        used.into_iter()
            .map(|used| used.line.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    [definitions(before), own.to_owned(), definitions(after)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Where the lines of `between` that end straight above the paragraph after
/// them begin. They are link definitions, since no block holds them, and what
/// follows one goes on with it: the paragraph `2. two` would be a list without
/// them.
fn straight_under(markdown: &str, between: Range<usize>) -> usize {
    let lines = markdown[between.clone()]
        .split_inclusive('\n')
        .rev()
        .take_while(|line| !line.trim().is_empty());
    between.end - lines.map(str::len).sum::<usize>()
}

/// The whole lines of `markdown` that `span` stands on, since a top-level
/// block shares none of its lines: the indent it begins under, which says what
/// it and the lines under it are, and no blank line or line end after it.
fn whole_lines(markdown: &str, span: Range<usize>) -> Range<usize> {
    const LINE_ENDS: [char; 2] = ['\n', '\r'];
    let start = markdown[..span.start]
        .rfind(LINE_ENDS)
        .map_or(0, |line_end| line_end + 1);
    let last = span.start + markdown[span.clone()].trim_end().len();
    let end = markdown[last..]
        .find(LINE_ENDS)
        .map_or(markdown.len(), |line_end| last + line_end);
    start..end
}

/// The definition of `label`, on one line of its own: where it stands it may
/// be inside a quotation or a list, its lines carrying what those are marked
/// by.
fn definition_of(label: &str, destination: &str, title: Option<&str>) -> String {
    let mut line = format!("[{label}]: <{}>", escaped(destination));
    if let Some(title) = title {
        line.push_str(&format!(" \"{}\"", escaped(title)));
    }
    line
}

/// `text`, which the parser has taken the escapes out of, written so that it
/// reads as itself between angle brackets or quotation marks.
fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' | '<' | '>' | '"' | '&' => escaped.extend(['\\', character]),
            '\n' | '\r' => escaped.push(' '),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[cfg(test)]
mod tests;
