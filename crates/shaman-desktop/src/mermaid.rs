//! Native streaming Mermaid diagrams inside desktop Markdown surfaces (issue #1212).
//!
//! Renders supported ```` ```mermaid ```` fences through Rune's native streaming
//! renderer (`rune_kit::mermaid`) with its default complexity limits, wraps each
//! rendered diagram with an accessible name derived from type and title plus a
//! per-diagram source toggle, and turns failed, unsupported, or oversized fences
//! into syntax-highlighted Mermaid source with a short failure reason.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use rune::{El, Tx, col, rich, row, text};
use rune_kit::mermaid::MermaidError;
use rune_kit::syntax::{Highlight, Highlighter, Paint, Syntax, SyntaxTheme};
use rune_kit::{
    Button, ButtonVariant, ControlSize, InputEdit, InputTransform, Kit, Markdown, MarkdownStyle,
};
use shaman_protocol::SessionReference;

use crate::pictures::markdown::MARKDOWN_OPTIONS;
use crate::window::Window;

/// Internal fenced-code info tag used by [`fallback_transform`] to route a failed,
/// unsupported, or oversized Mermaid fence through `Markdown::code_frame` while
/// leaving the original Markdown untouched.
// Workaround over Rune: `rune_kit::Markdown` falls back to an unframed `code` block
// when a Mermaid diagram fails to render, invoking neither `diagram_frame` nor
// `code_frame`. Removed once `rune_kit::Markdown` invokes a failed-diagram frame
// callback (carrying the `MermaidError` and raw source).
const FALLBACK_LANG: &str = "shaman-mermaid-fallback";

/// Maximum source bytes highlighted synchronously, matching `rune_kit::syntax`.
// Workaround over Rune: `rune_kit::syntax` keeps its synchronous byte ceiling private
// and `rune-highlights` has no built-in Mermaid lexer. Removed once `rune-highlights`
// ships a Mermaid lexer or `rune_kit::syntax` exports its synchronous ceiling.
const MAX_HIGHLIGHT_BYTES: usize = 128 * 1024;

/// Element key for the `index`th Mermaid diagram container in a Markdown surface.
pub(crate) fn diagram_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}")
}

/// Element key for the per-diagram source/diagram toggle button.
pub(crate) fn toggle_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-toggle")
}

/// Whether `target_key` is a Mermaid source toggle button belonging to `key_prefix`.
pub(crate) fn is_toggle_key_for(key_prefix: &str, target_key: &str) -> bool {
    target_key
        .strip_prefix(key_prefix)
        .and_then(|rest| rest.strip_prefix("-mermaid-"))
        .and_then(|rest| rest.strip_suffix("-toggle"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// Element key for the highlighted Mermaid source block (toggled or fallback).
pub(crate) fn source_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-source")
}

/// Element key for the short failure reason shown above a fallback Mermaid source block.
pub(crate) fn reason_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-reason")
}

/// Unique identity for one Mermaid diagram inside a desktop Markdown surface.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct DiagramId {
    pub(crate) scope: String,
    pub(crate) index: usize,
}

impl DiagramId {
    pub(crate) fn new(scope: impl Into<String>, index: usize) -> Self {
        Self {
            scope: scope.into(),
            index,
        }
    }
}

/// Window-scoped per-diagram source toggle state. Diagrams render by default;
/// only diagrams present in `show_source` display their highlighted source instead.
#[derive(Clone, Debug, Default)]
pub(crate) struct MermaidState {
    show_source: HashSet<DiagramId>,
}

impl MermaidState {
    pub(crate) fn is_empty(&self) -> bool {
        self.show_source.is_empty()
    }

    pub(crate) fn toggle(&mut self, id: DiagramId) -> bool {
        if self.show_source.remove(&id) {
            false
        } else {
            self.show_source.insert(id);
            true
        }
    }

    /// Hash of the toggled diagram indices belonging to `scope`, or `0` when
    /// none are toggled (O(1) fast path for memo keys).
    pub(crate) fn scope_digest(&self, scope: &str) -> u64 {
        if self.show_source.is_empty() {
            return 0;
        }
        let mut indices: Vec<usize> = self
            .show_source
            .iter()
            .filter(|id| id.scope == scope)
            .map(|id| id.index)
            .collect();
        if indices.is_empty() {
            return 0;
        }
        indices.sort_unstable();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        indices.hash(&mut hasher);
        hasher.finish()
    }

    fn shown_in_scope(&self, scope: &str) -> HashSet<usize> {
        if self.show_source.is_empty() {
            return HashSet::new();
        }
        self.show_source
            .iter()
            .filter(|id| id.scope == scope)
            .map(|id| id.index)
            .collect()
    }
}

/// Extracted human-readable diagram type and optional title for accessible naming.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiagramMeta {
    pub(crate) kind: &'static str,
    pub(crate) title: Option<String>,
}

impl DiagramMeta {
    /// Accessible name combining diagram type and title (e.g. `"Flowchart: Request flow"`),
    /// or type alone when untitled (`"Flowchart"`).
    pub(crate) fn accessible_name(&self) -> String {
        match &self.title {
            Some(title) if !title.is_empty() => format!("{}: {title}", self.kind),
            _ => self.kind.to_owned(),
        }
    }
}

/// Extracts diagram type and title from Mermaid source, handling YAML front matter,
/// comments/directives, body `title` lines, inline `pie title`, `accTitle`, and C4 `Title(...)`.
pub(crate) fn metadata(source: &str) -> DiagramMeta {
    let mut fm_title: Option<String> = None;
    let mut in_directive = false;
    let mut cleaned_lines: Vec<&str> = Vec::new();
    for raw in source.lines() {
        let line = raw.trim();
        let text = if in_directive || line.starts_with("%%{") {
            let Some((_, rest)) = line.split_once("}%%") else {
                in_directive = true;
                continue;
            };
            in_directive = false;
            rest.trim()
        } else {
            line
        };
        if text.is_empty() || text.starts_with("%%") {
            continue;
        }
        cleaned_lines.push(text);
    }

    let mut idx = 0usize;
    if cleaned_lines.first().copied() == Some("---") {
        idx += 1;
        while idx < cleaned_lines.len() {
            let line = cleaned_lines[idx];
            idx += 1;
            if line == "---" {
                break;
            }
            if let Some(rest) = line.strip_prefix("title:") {
                let cleaned = clean_title(rest);
                if !cleaned.is_empty() {
                    fm_title = Some(cleaned);
                }
            }
        }
    }

    let Some(header_line) = cleaned_lines.get(idx).copied() else {
        return DiagramMeta {
            kind: "Mermaid diagram",
            title: fm_title,
        };
    };

    let (header_word, header_rest) = header_line
        .split_once(|c: char| c.is_whitespace() || c == ';')
        .unwrap_or((header_line, ""));
    let kind = diagram_kind(header_word);

    let mut body_title: Option<String> = None;
    let mut acc_title: Option<String> = None;

    // `pie` supports inline `pie [showData] title Some title` on the header line.
    if header_word == "pie" {
        let rest = header_rest.trim();
        let after_show = rest
            .strip_prefix("showData")
            .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
            .map_or(rest, str::trim);
        if let Some(after_title) = strip_title_statement(after_show, false) {
            let cleaned = clean_title(after_title);
            if !cleaned.is_empty() {
                body_title = Some(cleaned);
            }
        }
    }

    let allows_body_title = supports_body_title(header_word);
    let mut brace_depth = 0usize;

    for &line in &cleaned_lines[idx + 1..] {
        if let Some(rest) = line
            .strip_prefix("accTitle")
            .and_then(|r| r.trim_start().strip_prefix(':'))
        {
            let cleaned = clean_title(rest);
            if !cleaned.is_empty() {
                acc_title = Some(cleaned);
            }
            continue;
        }
        if brace_depth == 0 {
            if allows_body_title
                && let Some(rest) = strip_title_statement(line, header_word == "sequenceDiagram")
            {
                let cleaned = clean_title(rest);
                if !cleaned.is_empty() {
                    body_title = Some(cleaned);
                }
            } else if header_word.starts_with("C4")
                && let Some(inner) = line
                    .strip_prefix("Title(")
                    .and_then(|r| r.strip_suffix(')'))
            {
                let cleaned = clean_title(inner);
                if !cleaned.is_empty() {
                    body_title = Some(cleaned);
                }
            }
        }
        for b in line.bytes() {
            match b {
                b'{' => brace_depth += 1,
                b'}' => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            }
        }
    }

    DiagramMeta {
        kind,
        title: acc_title.or(body_title).or(fm_title),
    }
}

/// Maps a recognized Rune Mermaid header keyword to its reader-facing English name.
fn known_diagram_kind(header: &str) -> Option<&'static str> {
    let trimmed = header.trim_end_matches(':');
    match trimmed {
        "graph" | "flowchart" => Some("Flowchart"),
        "sequenceDiagram" => Some("Sequence diagram"),
        "stateDiagram" | "stateDiagram-v2" => Some("State diagram"),
        "classDiagram" => Some("Class diagram"),
        "erDiagram" => Some("Entity relationship diagram"),
        "gantt" => Some("Gantt chart"),
        "pie" => Some("Pie chart"),
        "mindmap" => Some("Mind map"),
        "timeline" => Some("Timeline"),
        "journey" => Some("User journey"),
        "gitGraph" => Some("Git graph"),
        "quadrantChart" => Some("Quadrant chart"),
        "xychart-beta" | "xychart" => Some("XY chart"),
        "sankey-beta" | "sankey" => Some("Sankey diagram"),
        "block-beta" | "block" => Some("Block diagram"),
        "requirementDiagram" => Some("Requirement diagram"),
        "C4Context" | "C4Container" | "C4Component" | "C4Dynamic" | "C4Deployment" => {
            Some("C4 diagram")
        }
        _ => None,
    }
}

fn diagram_kind(header: &str) -> &'static str {
    known_diagram_kind(header).unwrap_or("Mermaid diagram")
}

/// Whether `header` names a Mermaid diagram type that recognizes a top-level `title <text>`
/// statement in its body (matching `rune-mermaid`, excluding types such as `mindmap` where
/// bare lines are nodes).
fn supports_body_title(header: &str) -> bool {
    matches!(
        header,
        "graph"
            | "flowchart"
            | "sequenceDiagram"
            | "stateDiagram"
            | "stateDiagram-v2"
            | "classDiagram"
            | "erDiagram"
            | "gantt"
            | "pie"
            | "timeline"
            | "journey"
            | "quadrantChart"
            | "xychart-beta"
            | "xychart"
            | "C4Context"
            | "C4Container"
            | "C4Component"
            | "C4Dynamic"
            | "C4Deployment"
    )
}

/// Matches a top-level `title <text>` statement, rejecting member declarations (`title: String`),
/// state descriptions (`title : desc`), node definitions (`title[Label]`), and edges (`title --> B`).
/// Sequence diagrams uniquely allow `title: <text>` syntax.
fn strip_title_statement(line: &str, allow_colon: bool) -> Option<&str> {
    let rest = line.strip_prefix("title")?;
    if allow_colon {
        let trimmed = rest.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let text = after_colon.trim();
            return (!text.is_empty()).then_some(text);
        }
    }
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let trimmed = rest.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(':')
        || arrow_len(trimmed).is_some()
        || trimmed.starts_with("--")
        || trimmed.starts_with("-.")
        || trimmed.starts_with("==")
        || trimmed.starts_with("~~")
    {
        return None;
    }
    Some(trimmed)
}

fn clean_title(raw: &str) -> String {
    let trimmed = raw.trim();
    let unquoted = if let Some(inner) = trimmed.strip_prefix('"').and_then(|r| r.strip_suffix('"'))
    {
        inner.replace("\\\"", "\"")
    } else if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|r| r.strip_suffix('\''))
    {
        inner.to_owned()
    } else {
        trimmed.to_owned()
    };
    unquoted
        .replace("<br/>", " ")
        .replace("<br />", " ")
        .replace("<br>", " ")
        .replace("\\n", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Short, reader-facing explanation for a Mermaid rendering failure.
pub(crate) fn short_reason(error: &MermaidError) -> String {
    match error {
        MermaidError::Empty => "Diagram source is empty".to_owned(),
        MermaidError::UnsupportedDiagram { header } => {
            format!("Unsupported diagram type: {header}")
        }
        MermaidError::ItemLimitExceeded { limit, kind, .. } => {
            format!("Diagram exceeds limit of {limit} {kind}")
        }
        MermaidError::DepthLimitExceeded { limit, .. } => {
            format!("Diagram exceeds maximum nesting depth ({limit})")
        }
        MermaidError::LayoutLimitExceeded { .. } => {
            "Diagram exceeds layout complexity limit".to_owned()
        }
        MermaidError::NoItems {
            line: Some(line), ..
        } => format!("Could not parse diagram (line {line})"),
        MermaidError::NoItems { line: None, .. } => "Could not parse diagram".to_owned(),
        _ => "Could not render diagram".to_owned(),
    }
}

/// Linear-time syntax highlighter for Mermaid source blocks using semantic [`Syntax`]
/// kinds so colours follow the active theme's [`SyntaxTheme`].
pub(crate) fn highlight_mermaid(code: &str) -> Vec<Highlight> {
    let src = if code.len() > MAX_HIGHLIGHT_BYTES {
        let mut end = MAX_HIGHLIGHT_BYTES;
        while end > 0 && !code.is_char_boundary(end) {
            end -= 1;
        }
        &code[..end]
    } else {
        code
    };
    let bytes = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        // Line comments (`%% ...`) and directives (`%%{...}%%`)
        if b == b'%' && bytes.get(i + 1) == Some(&b'%') {
            let start = i;
            if bytes.get(i + 2) == Some(&b'{') {
                if let Some(rel) = src[i + 3..].find("}%%") {
                    i = i + 3 + rel + 3;
                } else {
                    i = bytes.len();
                }
            } else {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            out.push((start..i, Paint::Kind(Syntax::Comment)));
            continue;
        }
        // Double-quoted strings
        if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    break;
                }
                i += 1;
            }
            out.push((start..i, Paint::Kind(Syntax::String)));
            continue;
        }
        // Backtick markdown strings
        if b == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' && bytes[i] != b'\n' {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            out.push((start..i, Paint::Kind(Syntax::String)));
            continue;
        }
        // Front matter fence `---` on its own line
        if (i == 0 || bytes[i - 1] == b'\n')
            && src[i..].starts_with("---")
            && matches!(bytes.get(i + 3), None | Some(b'\n' | b'\r'))
        {
            out.push((i..i + 3, Paint::Kind(Syntax::Punctuation)));
            i += 3;
            continue;
        }
        // Mermaid arrows and connectors (`-->`, `-.->`, `==>`, `->>`, `-->>`, `:::`, `<|--`, etc.)
        if let Some(len) = arrow_len(&src[i..]) {
            out.push((i..i + len, Paint::Kind(Syntax::Operator)));
            i += len;
            continue;
        }
        // Numbers (including decimals and durations like `3d` or dates like `2026-01-01`)
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'%' | b'-' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
            {
                i += 1;
            }
            out.push((start..i, Paint::Kind(Syntax::Number)));
            continue;
        }
        // Identifiers / keywords (allow hyphenated Mermaid keywords like `xychart-beta`, `stateDiagram-v2`, `x-axis`)
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || (bytes[i] == b'-'
                        && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric)))
            {
                i += 1;
            }
            let word = &src[start..i];
            if is_diagram_header(word) {
                out.push((start..i, Paint::Kind(Syntax::Type)));
            } else if is_mermaid_keyword(word) {
                out.push((start..i, Paint::Kind(Syntax::Keyword)));
            }
            continue;
        }
        // Punctuation brackets/delimiters
        if matches!(
            b,
            b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'|' | b':' | b';'
        ) {
            out.push((i..i + 1, Paint::Kind(Syntax::Punctuation)));
            i += 1;
            continue;
        }
        // Advance one UTF-8 char
        let ch = src[i..].chars().next().map_or(1, char::len_utf8);
        i += ch;
    }
    out
}

fn arrow_len(rest: &str) -> Option<usize> {
    const OPS: &[&str] = &[
        "<<-->>", "<<->>", "-.->", "<-->", "-->>", "..|>", "<|--", "||--o{", "}|..|{", "||--|{",
        "}o--||", "--x", "--o", "->>", "-->", "---", "-.-", "==>", "===", "~~~", "..>", "*--",
        "o--", ":::", "->", "-x", "-)", "--)",
    ];
    for op in OPS {
        if rest.starts_with(op) {
            return Some(op.len());
        }
    }
    None
}

fn is_diagram_header(word: &str) -> bool {
    known_diagram_kind(word).is_some()
}

fn is_mermaid_keyword(word: &str) -> bool {
    matches!(
        word,
        "TD" | "TB"
            | "BT"
            | "LR"
            | "RL"
            | "subgraph"
            | "end"
            | "direction"
            | "participant"
            | "actor"
            | "activate"
            | "deactivate"
            | "Note"
            | "note"
            | "over"
            | "left"
            | "right"
            | "of"
            | "loop"
            | "alt"
            | "else"
            | "opt"
            | "par"
            | "and"
            | "critical"
            | "option"
            | "break"
            | "rect"
            | "box"
            | "autonumber"
            | "create"
            | "destroy"
            | "as"
            | "state"
            | "class"
            | "namespace"
            | "section"
            | "title"
            | "accTitle"
            | "accDescr"
            | "dateFormat"
            | "axisFormat"
            | "tickInterval"
            | "excludes"
            | "inclusiveEndDates"
            | "showData"
            | "commit"
            | "branch"
            | "checkout"
            | "switch"
            | "merge"
            | "cherry-pick"
            | "x-axis"
            | "y-axis"
            | "bar"
            | "line"
            | "quadrant-1"
            | "quadrant-2"
            | "quadrant-3"
            | "quadrant-4"
            | "columns"
            | "space"
            | "style"
            | "classDef"
            | "linkStyle"
            | "click"
            | "Person"
            | "System"
            | "Container"
            | "Component"
            | "Boundary"
            | "Rel"
            | "BiRel"
            | "requirement"
            | "element"
    )
}

/// Shared highlighter that colours Mermaid fences (both raw `mermaid` and internal
/// fallback blocks) and delegates every other language to Rune's built-in highlighter.
pub(crate) fn highlighter() -> Highlighter {
    Highlighter::new(|lang, code| {
        if lang.is_some_and(|l| {
            l.eq_ignore_ascii_case("mermaid") || l.eq_ignore_ascii_case(FALLBACK_LANG)
        }) {
            highlight_mermaid(code)
        } else {
            Highlighter::builtin().highlight(lang, code).to_vec()
        }
    })
}

/// Fast O(n) check before doing any Mermaid-specific parsing or transform setup.
pub(crate) fn may_contain_mermaid(markdown: &str) -> bool {
    markdown
        .as_bytes()
        .windows(7)
        .any(|w| w.eq_ignore_ascii_case(b"mermaid"))
}

/// One ```` ```mermaid ```` fence located in a Markdown document, indexed to match
/// `rune_kit::Markdown`'s `DiagramFrame::index` / `CodeFrame::index`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MermaidFence {
    pub(crate) index: usize,
    /// Fence body normalized identically to `rune_kit`'s `push_code` (single trailing line
    /// break stripped, or trailing line breaks stripped at EOF) so toggled and fallback views
    /// show identical text.
    pub(crate) source: String,
    pub(crate) open: bool,
    /// Whether the raw fence text ended with `\n` before trailing-newline trimming.
    pub(crate) line_ended: bool,
    /// Byte range of the info word `"mermaid"` on the opening fence line.
    info_word_range: std::ops::Range<usize>,
}

/// Scans `markdown` for all ```` ```mermaid ```` fences, numbering them with the exact
/// source-block index (`Block::Code` + `Block::Mermaid`, excluding `diff`/`patch`)
/// that `rune_kit::Markdown` assigns.
// Workaround over Rune: `rune_kit::Markdown` neither exposes parsed fence ordinals /
// raw unclipped open-fence text on `DiagramFrame` nor invokes a frame callback when a
// Mermaid fence fails to draw. Removed once `rune_kit::Markdown` supplies full raw source
// on `DiagramFrame` and invokes a failed-diagram frame callback.
pub(crate) fn mermaid_fences(markdown: &str) -> Vec<MermaidFence> {
    if !may_contain_mermaid(markdown) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut source_index = 0usize;
    let mut active: Option<(usize, bool, bool, std::ops::Range<usize>, String)> = None;

    for (event, range) in Parser::new_ext(markdown, MARKDOWN_OPTIONS).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => match kind {
                CodeBlockKind::Fenced(info) => {
                    let word = info
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .next()
                        .unwrap_or("");
                    let lower = word.to_ascii_lowercase();
                    if lower == "diff" || lower == "patch" {
                        continue;
                    }
                    if lower == "mermaid" {
                        let block_slice = &markdown[range.clone()];
                        let open = !fence_closed(block_slice);
                        let eof = range.end >= markdown.len();
                        let word_range = find_info_word_range(markdown, range.start, word.len())
                            .unwrap_or(range.start..range.start);
                        active = Some((source_index, open, eof, word_range, String::new()));
                    }
                    source_index += 1;
                }
                CodeBlockKind::Indented => {
                    source_index += 1;
                }
            },
            Event::Text(text) => {
                if let Some((_, _, _, _, ref mut buf)) = active {
                    buf.push_str(&text);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((index, open, eof, info_word_range, mut source)) = active.take() {
                    let line_ended = source.ends_with('\n');
                    // Mirror `rune_kit`'s `push_code` trimming so toggled and fallback source
                    // blocks display the exact same lines with no extra trailing blank line.
                    if eof && open {
                        source.truncate(source.trim_end_matches(['\n', '\r']).len());
                    } else if line_ended {
                        source.pop();
                        if source.ends_with('\r') {
                            source.pop();
                        }
                    }
                    out.push(MermaidFence {
                        index,
                        source,
                        open,
                        line_ended,
                        info_word_range,
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// Mirrors `rune_kit`'s `fence_closed` check for whether a fenced code block ends with a
/// closing fence line of at least as many matching fence characters (` or ~).
// Workaround over Rune: `rune_kit::markdown` keeps fence-closure detection crate-private.
// Removed once `rune_kit::Markdown` invokes a failed-diagram frame callback or exposes
// parsed fence metadata publicly.
fn fence_closed(block: &str) -> bool {
    let trimmed = block.trim_end_matches(['\r', '\n']);
    let Some((first_line, rest)) = trimmed.split_once('\n') else {
        return false;
    };
    let open_trimmed = first_line.trim_start();
    let Some(fence_ch) = open_trimmed
        .bytes()
        .next()
        .filter(|&b| b == b'`' || b == b'~')
    else {
        return false;
    };
    let open_count = open_trimmed.bytes().take_while(|&b| b == fence_ch).count();
    if open_count < 3 {
        return false;
    }
    let last_line = rest.rsplit('\n').next().unwrap_or("");
    let close_trimmed = last_line.trim_start_matches([' ', '\t', '>']);
    let close_count = close_trimmed.bytes().take_while(|&b| b == fence_ch).count();
    close_count >= open_count && close_trimmed[close_count..].trim().is_empty()
}

fn find_info_word_range(
    markdown: &str,
    block_start: usize,
    word_len: usize,
) -> Option<std::ops::Range<usize>> {
    let tail = markdown.get(block_start..)?;
    let line_end = tail.find('\n').unwrap_or(tail.len());
    let line = &tail[..line_end];
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'>') {
        pos += 1;
    }
    let fence_ch = *bytes.get(pos)?;
    if fence_ch != b'`' && fence_ch != b'~' {
        return None;
    }
    while pos < bytes.len() && bytes[pos] == fence_ch {
        pos += 1;
    }
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    let start = block_start + pos;
    let end = start + word_len;
    (end <= markdown.len() && markdown[start..end].eq_ignore_ascii_case("mermaid"))
        .then_some(start..end)
}

/// The lines of `source` that Rune's Mermaid renderer evaluates: complete lines whenever the
/// fence is `open` (even after streaming settles), otherwise the whole fence body.
// Workaround over Rune: matches `rune_kit`'s `push_code` (`coloured`) and `Renderer::mermaid`
// open-fence slice rule so our classifier agrees with what Rune draws. Removed once
// `rune_kit::Markdown` exposes a failed-diagram frame callback directly.
fn evaluated_lines(source: &str, open: bool, line_ended: bool) -> &str {
    if !open || line_ended {
        source
    } else {
        source.rfind('\n').map_or("", |i| &source[..i])
    }
}

/// Single classification of a Mermaid fence shared by the fallback transform, fallback
/// frame rendering, and Transcript keyboard stop discovery.
#[derive(Clone, Debug, Eq, PartialEq)]
enum FenceOutcome {
    /// Rune draws the diagram card and invokes `diagram_frame`.
    Drawn,
    /// Open streaming fence with a recognized header waiting for its first complete item;
    /// Rune holds an empty placeholder until complete drawable lines arrive.
    Held,
    /// Rendering fails (unsupported, oversized, over-nested, invalid, or settled unclosed
    /// fence with no complete drawable lines); routed to highlighted source + short reason.
    Failed(String),
}

fn classify_fence(
    source: &str,
    open: bool,
    line_ended: bool,
    streaming: bool,
    style: &MarkdownStyle,
) -> FenceOutcome {
    let lines = evaluated_lines(source, open, line_ended);
    match rune_kit::mermaid::try_render(lines, style) {
        Ok(_) => FenceOutcome::Drawn,
        Err(err) => {
            if open
                && streaming
                && matches!(err, MermaidError::Empty | MermaidError::NoItems { .. })
                && rune_kit::mermaid::may_draw(lines)
            {
                FenceOutcome::Held
            } else {
                FenceOutcome::Failed(short_reason(&err))
            }
        }
    }
}

/// Pre-parse transform that routes failed, unsupported, or oversized Mermaid fences to
/// [`FALLBACK_LANG`] while preserving raw source offsets and leaving drawable fences native.
fn fallback_transform(streaming: bool, style: MarkdownStyle) -> InputTransform {
    let style = Rc::new(style);
    InputTransform::new(move |slice: &str| {
        mermaid_fences(slice)
            .into_iter()
            .filter(|fence| {
                !fence.info_word_range.is_empty()
                    && matches!(
                        classify_fence(
                            &fence.source,
                            fence.open,
                            fence.line_ended,
                            streaming,
                            &style,
                        ),
                        FenceOutcome::Failed(_)
                    )
            })
            .map(|fence| InputEdit::new(fence.info_word_range, FALLBACK_LANG))
            .collect()
    })
    .key(streaming)
}

/// Returns the fence indices of Mermaid blocks in `markdown` that currently draw a
/// toggleable diagram (used by Transcript keyboard navigation).
pub(crate) fn toggleable_diagram_indices(
    markdown: &str,
    streaming: bool,
    style: &MarkdownStyle,
) -> Vec<usize> {
    mermaid_fences(markdown)
        .into_iter()
        .filter(|fence| {
            matches!(
                classify_fence(
                    &fence.source,
                    fence.open,
                    fence.line_ended,
                    streaming,
                    style,
                ),
                FenceOutcome::Drawn
            )
        })
        .map(|fence| fence.index)
        .collect()
}

/// Transcript roving-focus context passed when rendering Mermaid inside a Transcript row.
pub(crate) struct TranscriptFocusContext<'a> {
    pub(crate) session: &'a SessionReference,
    pub(crate) selected: Option<&'a str>,
}

/// Parameters for wiring Mermaid rendering, per-diagram source toggles, accessible names,
/// and failure fallbacks onto a `rune_kit::Markdown` builder.
pub(crate) struct MermaidContext<'a> {
    pub(crate) scope: String,
    pub(crate) key_prefix: &'a str,
    pub(crate) streaming: bool,
    pub(crate) transcript_focus: Option<TranscriptFocusContext<'a>>,
    pub(crate) markdown_style: &'a MarkdownStyle,
    pub(crate) syntax: &'a SyntaxTheme,
    pub(crate) kit: &'a Kit,
}

/// Unique toggle-state scope for a Transcript unit (Agent Message or Reasoning block).
pub(crate) fn transcript_scope(session: &SessionReference, unit_key: &str) -> String {
    format!("session:{}:{unit_key}", session.session_id)
}

/// Unique toggle-state scope for an issue description or comment body.
pub(crate) fn issue_scope(at: &shaman_client_model::issues::IssueAt, body_key: &str) -> String {
    format!("issue:{}:{}:{body_key}", at.issue.scope, at.issue.key)
}

/// Enhances `md` with native streaming Mermaid framing, per-diagram source toggles,
/// accessible names from type and title, Mermaid syntax highlighting, and failure fallbacks.
///
/// Returns `md` unchanged when `markdown_src` contains no Mermaid fences.
pub(crate) fn apply(
    md: Markdown,
    markdown_src: &str,
    ctx: MermaidContext<'_>,
    window: &Window,
) -> Markdown {
    if !may_contain_mermaid(markdown_src) {
        return md;
    }

    let fences = mermaid_fences(markdown_src);
    if fences.is_empty() {
        return md;
    }

    let raw_fences: Rc<HashMap<usize, (String, bool)>> = Rc::new(
        fences
            .into_iter()
            .map(|fence| (fence.index, (fence.source, fence.line_ended)))
            .collect(),
    );
    let shown_indices: Rc<HashSet<usize>> = Rc::new(window.mermaid.shown_in_scope(&ctx.scope));
    let scope_digest = window.mermaid.scope_digest(&ctx.scope);

    let key_prefix: Rc<str> = Rc::from(ctx.key_prefix);
    let scope: Rc<str> = Rc::from(ctx.scope.as_str());
    let kit = ctx.kit.clone();
    let syntax = *ctx.syntax;
    let style_for_fallback = ctx.markdown_style.clone();
    let transcript_session = ctx.transcript_focus.as_ref().map(|t| t.session.clone());
    let transcript_selected: Option<Rc<str>> = ctx
        .transcript_focus
        .as_ref()
        .and_then(|t| t.selected.map(Rc::from));

    let diagram_key_prefix = key_prefix.clone();
    let diagram_scope = scope.clone();
    let diagram_kit = kit.clone();
    let diagram_syntax = syntax;
    let diagram_fences = raw_fences.clone();
    let diagram_shown = shown_indices.clone();

    let code_key_prefix = key_prefix;
    let code_kit = kit;
    let code_syntax = syntax;
    let code_style = style_for_fallback.clone();
    let code_fences = raw_fences;
    let streaming = ctx.streaming;

    let frame_cache_key = (
        scope_digest,
        streaming,
        ctx.kit.dark,
        window.theme.identity(),
        ctx.transcript_focus
            .as_ref()
            .and_then(|t| t.selected)
            .map(str::to_owned),
    );

    md.input_transform(fallback_transform(streaming, style_for_fallback))
        .highlighter(highlighter())
        .diagram_frame_key(frame_cache_key.clone())
        .code_frame_key(frame_cache_key)
        .diagram_frame(move |card, frame| {
            let full_source = diagram_fences
                .get(&frame.index)
                .map_or(frame.source, |(src, _)| src.as_str());
            let meta = metadata(full_source);
            let accessible = meta.accessible_name();
            let showing_source = diagram_shown.contains(&frame.index);

            let d_key = diagram_key(&diagram_key_prefix, frame.index);
            let t_key = toggle_key(&diagram_key_prefix, frame.index);
            let s_key = source_key(&diagram_key_prefix, frame.index);

            // Dynamic action label without `aria-pressed` so assistive technology never
            // announces contradictory state like "Show diagram, pressed".
            let visible_toggle = if showing_source {
                "Show diagram"
            } else {
                "Show source"
            };
            let accessible_toggle = format!("{visible_toggle}, {accessible}");
            let toggle_id = DiagramId::new(diagram_scope.as_ref(), frame.index);

            let mut toggle_btn = Button::new(accessible_toggle)
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label_with(move |font, ink| text(visible_toggle).font(font).color(ink))
                .on_press(move |window: &mut Window| {
                    window.toggle_mermaid_source(toggle_id.clone());
                })
                .build(&diagram_kit)
                .key(t_key.clone())
                .press_on_return()
                .preserve_focus_on_press(true);

            if let Some(session) = transcript_session.clone() {
                let is_selected = transcript_selected.as_deref() == Some(t_key.as_str());
                let focus_key = t_key.clone();
                toggle_btn = toggle_btn
                    .keyboard_focus_only()
                    .focus_selected(is_selected)
                    .on_focus_change(move |window: &mut Window, focused: bool, _: &mut Tx| {
                        if focused {
                            window
                                .transcript_focus
                                .note_focused(session.clone(), focus_key.clone());
                        }
                    });
            }

            let caption = if showing_source {
                format!("{} · source", meta.kind)
            } else {
                meta.kind.to_owned()
            };

            let header = row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .child(
                    text(caption)
                        .font(diagram_kit.ty.small)
                        .color(diagram_kit.c.text_muted)
                        .truncate()
                        .min_w(0.0)
                        .a11y_hidden(),
                )
                .child(toggle_btn);

            let body = if showing_source {
                highlighted_source_card(
                    full_source,
                    &s_key,
                    &accessible,
                    None,
                    &diagram_syntax,
                    &diagram_kit,
                )
            } else {
                card.role("figure")
                    .label(accessible)
                    .description(full_source.trim().to_owned())
            };

            col()
                .key(d_key)
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .child(header)
                .child(body)
        })
        .code_frame(move |card, frame| {
            if frame.language != Some(FALLBACK_LANG) {
                return card;
            }
            let (source, line_ended) = code_fences
                .get(&frame.index)
                .map_or((frame.source, !frame.open), |(src, ended)| {
                    (src.as_str(), *ended)
                });
            let meta = metadata(source);
            let accessible = meta.accessible_name();
            let reason =
                match classify_fence(source, frame.open, line_ended, streaming, &code_style) {
                    FenceOutcome::Failed(reason) => reason,
                    FenceOutcome::Drawn | FenceOutcome::Held => {
                        "Could not render diagram".to_owned()
                    }
                };
            let d_key = diagram_key(&code_key_prefix, frame.index);
            let r_key = reason_key(&code_key_prefix, frame.index);
            let s_key = source_key(&code_key_prefix, frame.index);

            let header = row().w_full().min_w(0.0).gap(8.0).center_y().child(
                text(reason.clone())
                    .key(r_key)
                    .font(code_kit.ty.small)
                    .color(code_kit.c.text_muted)
                    .wrap()
                    .min_w(0.0),
            );

            let source_card = highlighted_source_card(
                source,
                &s_key,
                &accessible,
                Some(&reason),
                &code_syntax,
                &code_kit,
            );

            // Workaround over Rune: wrap in an outer unkeyed container because
            // `rune_kit::Markdown::code_frame` overwrites the returned element's top-level
            // key with its `b{i}` block key. Removed once `rune_kit::Markdown` preserves a
            // caller-supplied key on `code_frame`'s returned element.
            col().w_full().min_w(0.0).child(
                col()
                    .key(d_key)
                    .w_full()
                    .min_w(0.0)
                    .gap(4.0)
                    .child(header)
                    .child(source_card),
            )
        })
}

/// Syntax-highlighted, selectable Mermaid source block carrying its accessible figure
/// name (and optional failure reason description).
fn highlighted_source_card(
    source: &str,
    key: &str,
    accessible_name: &str,
    reason: Option<&str>,
    syntax: &SyntaxTheme,
    kit: &Kit,
) -> El {
    let highlights = highlight_mermaid(source);
    let spans = syntax.spans(&highlights, 0);
    let mut card = col()
        .key(key.to_owned())
        .role("figure")
        .label(accessible_name.to_owned())
        .dir(rune::Direction::Ltr)
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .radius(6.0)
        .fill(kit.c.layer_01)
        .border(0.5, kit.c.border_muted)
        .border_layout()
        .child(
            col().w_full().min_w(0.0).scroll_x().child(
                rich(source.to_owned(), spans)
                    .font(kit.ty.mono)
                    .color(kit.c.text_base)
                    .selectable(true),
            ),
        );
    if let Some(reason) = reason {
        card = card.description(reason.to_owned());
    }
    card
}

impl Window {
    /// Toggles one Mermaid diagram between rendered diagram and highlighted source.
    pub(crate) fn toggle_mermaid_source(&mut self, id: DiagramId) {
        self.mermaid.toggle(id);
    }

    /// Digest of toggled Mermaid diagrams inside Transcript virtual row `at`, or `0`
    /// when no diagram in the window is toggled (O(1) fast path for row memoization).
    pub(crate) fn row_mermaid_digest(&self, at: usize, session: &SessionReference) -> u64 {
        if self.mermaid.is_empty() {
            return 0;
        }
        self.model
            .read_transcript_row(at, |units| {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                let mut any = false;
                for unit in units {
                    let inner = match unit {
                        shaman_client_model::transcript::TranscriptUnit::TurnMember(inner) => {
                            inner.as_ref()
                        }
                        other => other,
                    };
                    let scope = transcript_scope(session, &inner.key().to_string());
                    let digest = self.mermaid.scope_digest(&scope);
                    if digest != 0 {
                        any = true;
                        scope.hash(&mut hasher);
                        digest.hash(&mut hasher);
                    }
                }
                if any { hasher.finish() } else { 0 }
            })
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests;
