//! Native streaming Mermaid diagrams inside desktop Markdown surfaces (issues #1212, #1215).
//!
//! Renders supported ```` ```mermaid ```` fences through Rune's native streaming
//! renderer (`rune_kit::mermaid`) with its default complexity limits, wraps each
//! rendered diagram with an accessible name derived from type and title plus a
//! toolbar, context menu, and keyboard equivalents for Expand, Show source, Copy
//! source, Copy image, Save as SVG, and Save as PNG, and turns failed, unsupported,
//! or oversized fences into syntax-highlighted Mermaid source with a short failure
//! reason.

pub(crate) mod export;
pub(crate) mod viewer;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use rune::{
    El, Key, KeyEvent, LiveRegion, PointerPress, PopupItem, PopupMenu, Tx, col, rich, row, text,
};
use rune_kit::mermaid::MermaidError;
use rune_kit::syntax::{Highlight, Highlighter, Paint, Syntax, SyntaxTheme};
use rune_kit::zoom_pan::ZoomPan;
use rune_kit::{
    Button, ButtonVariant, ControlSize, InputEdit, InputTransform, Kit, Markdown, MarkdownStyle,
};
use shaman_client_model::chord::{Chord, Key as ModelKey, Modifiers};
use shaman_client_model::commands::SemanticCommandId;
use shaman_protocol::{SessionReference, TextSelectionPlainText};

use crate::chords::matches;
use crate::composer::bare;
use crate::os::{SaveFileRequest, SaveOutcome};
use crate::pictures::markdown::MARKDOWN_OPTIONS;
use crate::theme::{self, Form};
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

/// Element key for the per-diagram Expand button.
pub(crate) fn expand_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-expand")
}

/// Element key for the per-diagram Copy source button.
pub(crate) fn copy_source_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-copy-source")
}

/// Element key for the per-diagram Copy image button.
pub(crate) fn copy_image_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-copy-image")
}

/// Element key for the per-diagram Save as SVG button.
pub(crate) fn save_svg_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-save-svg")
}

/// Element key for the per-diagram Save as PNG button.
pub(crate) fn save_png_key(key_prefix: &str, index: usize) -> String {
    format!("{key_prefix}-mermaid-{index}-save-png")
}

/// Ordered toolbar button keys for one drawable Mermaid diagram, matching left-to-right toolbar
/// presentation order (with the source toggle first as the primary vertical Transcript stop).
pub(crate) fn toolbar_keys(key_prefix: &str, index: usize) -> [String; 6] {
    [
        toggle_key(key_prefix, index),
        expand_key(key_prefix, index),
        copy_source_key(key_prefix, index),
        copy_image_key(key_prefix, index),
        save_svg_key(key_prefix, index),
        save_png_key(key_prefix, index),
    ]
}

/// Whether `target_key` is any Mermaid toolbar control button belonging to `key_prefix`.
pub(crate) fn is_control_key_for(key_prefix: &str, target_key: &str) -> bool {
    let Some(rest) = target_key
        .strip_prefix(key_prefix)
        .and_then(|rest| rest.strip_prefix("-mermaid-"))
    else {
        return false;
    };
    const SUFFIXES: &[&str] = &[
        "-toggle",
        "-expand",
        "-copy-source",
        "-copy-image",
        "-save-svg",
        "-save-png",
    ];
    SUFFIXES.iter().any(|suffix| {
        rest.strip_suffix(suffix)
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    })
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

/// Target diagram passed into semantic Mermaid commands from toolbar buttons, context menus,
/// keyboard shortcuts, and the expanded viewer.
#[derive(Clone, Debug)]
pub(crate) struct MermaidTarget {
    pub(crate) id: DiagramId,
    pub(crate) source: String,
    pub(crate) meta: DiagramMeta,
    pub(crate) trigger_key: Option<String>,
    pub(crate) renderable: bool,
}

/// Window-scoped Mermaid state: per-diagram source toggles, the expanded vector viewer, its
/// zoom/pan controller, and the last drawn light/dark form for theme-accurate exports.
#[derive(Debug)]
pub(crate) struct MermaidState {
    show_source: HashSet<DiagramId>,
    pub(crate) viewer: Option<viewer::MermaidViewer>,
    pub(crate) viewer_zoom: ZoomPan,
    last_form: Cell<Form>,
}

impl Default for MermaidState {
    fn default() -> Self {
        Self {
            show_source: HashSet::new(),
            viewer: None,
            viewer_zoom: ZoomPan::new(),
            last_form: Cell::new(Form::Dark),
        }
    }
}

impl MermaidState {
    pub(crate) fn is_empty(&self) -> bool {
        self.show_source.is_empty()
    }

    pub(crate) fn set_form(&self, form: Form) {
        self.last_form.set(form);
    }

    pub(crate) fn form(&self) -> Form {
        self.last_form.get()
    }

    pub(crate) fn set_viewer_canvas_size(&mut self, size: [f32; 2]) {
        if let Some(viewer) = self.viewer.as_mut()
            && size[0] > 0.0
            && size[1] > 0.0
        {
            viewer.canvas_size = size;
        }
    }

    pub(crate) fn close_viewer_quietly(&mut self) {
        self.viewer = None;
        self.viewer_zoom = ZoomPan::new();
    }

    pub(crate) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        if let Some(viewer) = self.viewer.as_mut()
            && let Some(session) = viewer.session.as_mut()
        {
            renames.apply_reference(session);
        }
    }

    pub(crate) fn is_showing_source(&self, id: &DiagramId) -> bool {
        self.show_source.contains(id)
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

/// One keyboard-navigable Mermaid diagram stop inside a Markdown body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DiagramKeyboardStop {
    /// Drawable Mermaid diagram with a 6-button toolbar.
    Rendered { index: usize },
    /// Failed/fallback Mermaid diagram with a keyboard-reachable `Copy source` button.
    Fallback { index: usize, source: String },
}

/// Returns the Mermaid diagram keyboard stops in `markdown` in document order (both rendered
/// toggleable diagrams and failed/fallback diagrams whose `Copy source` button is reachable by
/// keyboard).
pub(crate) fn diagram_keyboard_stops(
    markdown: &str,
    streaming: bool,
    style: &MarkdownStyle,
) -> Vec<DiagramKeyboardStop> {
    mermaid_fences(markdown)
        .into_iter()
        .filter_map(|fence| {
            match classify_fence(
                &fence.source,
                fence.open,
                fence.line_ended,
                streaming,
                style,
            ) {
                FenceOutcome::Drawn => Some(DiagramKeyboardStop::Rendered { index: fence.index }),
                FenceOutcome::Failed(_) => Some(DiagramKeyboardStop::Fallback {
                    index: fence.index,
                    source: fence.source,
                }),
                FenceOutcome::Held => None,
            }
        })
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
    let diagram_session = transcript_session.clone();
    let diagram_selected = transcript_selected.clone();

    let code_key_prefix = key_prefix;
    let code_scope = scope;
    let code_kit = kit;
    let code_syntax = syntax;
    let code_style = style_for_fallback.clone();
    let code_fences = raw_fences;
    let code_session = transcript_session;
    let code_selected = transcript_selected;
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
            let e_key = expand_key(&diagram_key_prefix, frame.index);
            let cs_key = copy_source_key(&diagram_key_prefix, frame.index);
            let ci_key = copy_image_key(&diagram_key_prefix, frame.index);
            let svg_key = save_svg_key(&diagram_key_prefix, frame.index);
            let png_key = save_png_key(&diagram_key_prefix, frame.index);
            let s_key = source_key(&diagram_key_prefix, frame.index);

            let base_target = MermaidTarget {
                id: DiagramId::new(diagram_scope.as_ref(), frame.index),
                source: full_source.to_owned(),
                meta: meta.clone(),
                trigger_key: Some(e_key.clone()),
                renderable: true,
            };

            // Dynamic action label without `aria-pressed` so assistive technology never
            // announces contradictory state like "Show diagram, pressed".
            let visible_toggle = if showing_source {
                "Show diagram"
            } else {
                "Show source"
            };

            let toggle_btn = toolbar_button(
                t_key,
                visible_toggle,
                format!("{visible_toggle}, {accessible}"),
                SemanticCommandId::DiagramSourceToggle,
                &base_target,
                diagram_session.as_ref(),
                diagram_selected.as_deref(),
                &diagram_kit,
            );
            let expand_btn = toolbar_button(
                e_key,
                "Expand",
                format!("Expand, {accessible}"),
                SemanticCommandId::DiagramExpand,
                &base_target,
                diagram_session.as_ref(),
                diagram_selected.as_deref(),
                &diagram_kit,
            );
            let copy_source_btn = toolbar_button(
                cs_key,
                "Copy source",
                format!("Copy source, {accessible}"),
                SemanticCommandId::DiagramCopySource,
                &base_target,
                diagram_session.as_ref(),
                diagram_selected.as_deref(),
                &diagram_kit,
            );
            let copy_image_btn = toolbar_button(
                ci_key,
                "Copy image",
                format!("Copy image, {accessible}"),
                SemanticCommandId::DiagramCopyImage,
                &base_target,
                diagram_session.as_ref(),
                diagram_selected.as_deref(),
                &diagram_kit,
            );
            let save_svg_btn = toolbar_button(
                svg_key,
                "Save as SVG",
                format!("Save as SVG, {accessible}"),
                SemanticCommandId::DiagramSaveSvg,
                &base_target,
                diagram_session.as_ref(),
                diagram_selected.as_deref(),
                &diagram_kit,
            );
            let save_png_btn = toolbar_button(
                png_key,
                "Save as PNG",
                format!("Save as PNG, {accessible}"),
                SemanticCommandId::DiagramSavePng,
                &base_target,
                diagram_session.as_ref(),
                diagram_selected.as_deref(),
                &diagram_kit,
            );

            let caption = if showing_source {
                format!("{} · source", meta.kind)
            } else {
                meta.kind.to_owned()
            };

            let actions = row()
                .gap(2.0)
                .center_y()
                .wrap()
                .child(toggle_btn)
                .child(expand_btn)
                .child(copy_source_btn)
                .child(copy_image_btn)
                .child(save_svg_btn)
                .child(save_png_btn);

            let header = row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .wrap()
                .child(
                    text(caption)
                        .font(diagram_kit.ty.small)
                        .color(diagram_kit.c.text_muted)
                        .truncate()
                        .min_w(0.0)
                        .a11y_hidden(),
                )
                .child(actions);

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

            let menu_target = base_target;
            col()
                .key(d_key)
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .on_secondary_press(move |window: &mut Window, press, tx| {
                    window.open_mermaid_context_menu(press, menu_target.clone(), false, tx);
                })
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
            let cs_key = copy_source_key(&code_key_prefix, frame.index);
            let s_key = source_key(&code_key_prefix, frame.index);

            let fallback_target = MermaidTarget {
                id: DiagramId::new(code_scope.as_ref(), frame.index),
                source: source.to_owned(),
                meta,
                trigger_key: Some(cs_key.clone()),
                renderable: false,
            };
            let copy_btn = toolbar_button(
                cs_key,
                "Copy source",
                format!("Copy source, {accessible}"),
                SemanticCommandId::DiagramCopySource,
                &fallback_target,
                code_session.as_ref(),
                code_selected.as_deref(),
                &code_kit,
            );

            let header = row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .justify_between()
                .child(
                    text(reason.clone())
                        .key(r_key)
                        .font(code_kit.ty.small)
                        .color(code_kit.c.text_muted)
                        .wrap()
                        .min_w(0.0),
                )
                .child(copy_btn);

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
                    .on_secondary_press(move |window: &mut Window, press, tx| {
                        window.open_mermaid_context_menu(press, fallback_target.clone(), false, tx);
                    })
                    .child(header)
                    .child(source_card),
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn toolbar_button(
    key: String,
    visible: &'static str,
    accessible: String,
    command: SemanticCommandId,
    target: &MermaidTarget,
    transcript_session: Option<&SessionReference>,
    transcript_selected: Option<&str>,
    kit: &Kit,
) -> El {
    let mut press_target = target.clone();
    press_target.trigger_key = Some(key.clone());
    let key_target = press_target.clone();

    let mut btn = Button::new(accessible)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label_with(move |font, ink| text(visible).font(font).color(ink))
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.dispatch_mermaid_command(command, &press_target, tx);
        })
        .build(kit)
        .key(key.clone())
        .press_on_return()
        .preserve_focus_on_press(true)
        .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            handle_inline_diagram_key(window, ev, &key_target, tx)
        });

    if let Some(session) = transcript_session.cloned() {
        let is_selected = transcript_selected == Some(key.as_str());
        let focus_key = key;
        btn = btn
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
    btn
}

/// Keyboard equivalents active when focus rests on any inline Mermaid diagram toolbar button:
/// `e` Expand, `s` Show source/diagram, `c` Copy source, `i` Copy image, `v`/`mod+s` Save as SVG,
/// `p`/`mod+shift+s` Save as PNG.
fn handle_inline_diagram_key(
    window: &mut Window,
    ev: &KeyEvent,
    target: &MermaidTarget,
    tx: &mut Tx,
) -> bool {
    if window.overlay_open() {
        return false;
    }
    let command = if matches(
        window.platform,
        ev,
        Chord::new(ModelKey::Char('s'), Modifiers::PRIMARY | Modifiers::SHIFT),
    ) {
        Some(SemanticCommandId::DiagramSavePng)
    } else if matches(window.platform, ev, Chord::primary('s')) {
        Some(SemanticCommandId::DiagramSaveSvg)
    } else if bare(ev.mods) {
        match &ev.key {
            Key::Text(ch) => match ch.as_str() {
                "e" | "E" => Some(SemanticCommandId::DiagramExpand),
                "s" | "S" => Some(SemanticCommandId::DiagramSourceToggle),
                "c" | "C" if tx.text_selection().is_none() => {
                    Some(SemanticCommandId::DiagramCopySource)
                }
                "i" | "I" => Some(SemanticCommandId::DiagramCopyImage),
                "v" | "V" => Some(SemanticCommandId::DiagramSaveSvg),
                "p" | "P" => Some(SemanticCommandId::DiagramSavePng),
                _ => None,
            },
            _ => None,
        }
    } else {
        None
    };

    let Some(command) = command else {
        return false;
    };
    if !target.renderable && command != SemanticCommandId::DiagramCopySource {
        return false;
    }
    if !tx.key_repeat() {
        window.dispatch_mermaid_command(command, target, tx);
    }
    true
}

/// Syntax-highlighted, selectable Mermaid source block carrying its accessible figure
/// name (and optional failure reason description).
pub(crate) fn highlighted_source_card(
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

/// Matches `rune_kit::markdown`'s list-interrupt rule (`N. ` / `N.\t` starting a line inside a
/// paragraph with non-empty trailing text).
fn is_list_interrupt_marker(src: &str, range: &std::ops::Range<usize>, text: &str) -> bool {
    let line_start = src[..range.start].rfind('\n').map_or(0, |i| i + 1);
    if !src[line_start..range.start]
        .chars()
        .all(|c| matches!(c, ' ' | '\t' | '>'))
    {
        return false;
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=9).contains(&digits)
        || (!text[digits..].starts_with(". ") && !text[digits..].starts_with(".\t"))
    {
        return false;
    }
    let len = digits + 2;
    let line_end = src[range.start..]
        .find('\n')
        .map_or(src.len(), |i| range.start + i);
    !src[range.start + len..line_end].trim().is_empty()
}

/// Top-level Markdown block byte ranges aligned with `rune_kit::Markdown`'s `b0`, `b1`, ...
/// block numbering (mirroring Rune's paragraph image lifting, `N. ` list interruption, and
/// default `HtmlBlock` omission), used when resolving Markdown-mode text selection copy from
/// handlers that bypass Rune's `El::selection_copy` (composer-focused `⌘C`/`Ctrl+C` and
/// context-menu `"Copy"`).
///
/// Returns `None` if the block count disagrees with `expected_blocks` (from
/// `rune_kit::markdown::parse`) so callers fall back safely rather than slicing a misaligned block.
// Workaround over Rune: `Tx::text_selection` does not expose `El::selection_copy`'s resolved
// Markdown slice to key/menu handlers outside Rune's own copy path. Removed once `Tx` exposes a
// method that runs `El::selection_copy` for the active selection.
fn top_level_block_ranges(
    markdown: &str,
    expected_blocks: usize,
) -> Option<Vec<std::ops::Range<usize>>> {
    let mut ranges = Vec::new();
    let mut block_depth = 0usize;
    let mut in_top_para = false;
    let mut para_inline_depth = 0usize;
    let mut in_lifted_image = false;
    let mut para_seg_start: Option<usize> = None;
    let mut interrupted_to_list: Option<usize> = None;

    let mut events = Parser::new_ext(markdown, MARKDOWN_OPTIONS)
        .into_offset_iter()
        .peekable();

    while let Some((event, range)) = events.next() {
        match event {
            Event::Start(Tag::Paragraph) if block_depth == 0 => {
                block_depth = 1;
                in_top_para = true;
                para_inline_depth = 0;
                in_lifted_image = false;
                para_seg_start = None;
                interrupted_to_list = None;
            }
            Event::End(TagEnd::Paragraph) if in_top_para && block_depth == 1 => {
                if let Some(list_start) = interrupted_to_list.take() {
                    ranges.push(list_start..range.end);
                } else if let Some(seg_start) = para_seg_start.take() {
                    ranges.push(seg_start..range.end);
                }
                in_top_para = false;
                block_depth = 0;
            }
            Event::Start(
                Tag::Heading { .. }
                | Tag::CodeBlock(_)
                | Tag::BlockQuote(_)
                | Tag::List(_)
                | Tag::Table(_),
            ) => {
                if block_depth == 0 {
                    let line_start = markdown[..range.start].rfind('\n').map_or(0, |i| i + 1);
                    ranges.push(line_start..range.end);
                }
                block_depth += 1;
            }
            Event::Start(Tag::HtmlBlock) => {
                // Default Rune dialect omits raw HTML blocks from `Vec<Block>`.
                block_depth += 1;
            }
            Event::End(
                TagEnd::Heading(_)
                | TagEnd::CodeBlock
                | TagEnd::BlockQuote(_)
                | TagEnd::List(_)
                | TagEnd::Table
                | TagEnd::HtmlBlock,
            ) => {
                block_depth = block_depth.saturating_sub(1);
            }
            Event::Start(Tag::Paragraph) => {
                block_depth += 1;
            }
            Event::End(TagEnd::Paragraph) => {
                block_depth = block_depth.saturating_sub(1);
            }
            Event::Rule if block_depth == 0 => {
                let line_start = markdown[..range.start].rfind('\n').map_or(0, |i| i + 1);
                ranges.push(line_start..range.end);
            }
            Event::Start(Tag::Image { dest_url, .. }) if in_top_para => {
                if !in_lifted_image
                    && para_inline_depth == 0
                    && interrupted_to_list.is_none()
                    && !dest_url.is_empty()
                {
                    if let Some(seg_start) = para_seg_start.take() {
                        ranges.push(seg_start..range.start);
                    }
                    ranges.push(range);
                    in_lifted_image = true;
                } else {
                    para_inline_depth += 1;
                }
            }
            Event::End(TagEnd::Image) if in_top_para => {
                if in_lifted_image {
                    in_lifted_image = false;
                } else {
                    para_inline_depth = para_inline_depth.saturating_sub(1);
                }
            }
            Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough | Tag::Link { .. })
                if in_top_para =>
            {
                if !in_lifted_image && interrupted_to_list.is_none() {
                    para_seg_start.get_or_insert(range.start);
                }
                para_inline_depth += 1;
            }
            Event::End(
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link,
            ) if in_top_para => {
                para_inline_depth = para_inline_depth.saturating_sub(1);
            }
            Event::SoftBreak | Event::HardBreak
                if in_top_para
                    && !in_lifted_image
                    && para_inline_depth == 0
                    && interrupted_to_list.is_none() =>
            {
                if let Some((Event::Text(next_text), next_range)) = events.peek()
                    && is_list_interrupt_marker(markdown, next_range, next_text)
                {
                    let list_start = markdown[..next_range.start]
                        .rfind('\n')
                        .map_or(0, |i| i + 1);
                    if let Some(seg_start) = para_seg_start.take() {
                        ranges.push(seg_start..range.start);
                    }
                    interrupted_to_list = Some(list_start);
                }
            }
            Event::Text(ref t)
                if in_top_para && !in_lifted_image && interrupted_to_list.is_none() =>
            {
                if !t.is_empty() {
                    para_seg_start.get_or_insert(range.start);
                }
            }
            Event::Code(_) | Event::InlineHtml(_)
                if in_top_para && !in_lifted_image && interrupted_to_list.is_none() =>
            {
                para_seg_start.get_or_insert(range.start);
            }
            _ => {}
        }
    }

    (ranges.len() == expected_blocks).then_some(ranges)
}

/// Parses the top-level block index (`b0`, `b1`, ...) after `"{unit_key}-text/"` in a Rune
/// element path (handling optional `g{n}/c{n}/` chunk prefixes).
fn block_index_in_markdown_path(path: &str, text_root_key: &str) -> Option<usize> {
    let mut segments = path.split('/');
    let _ = segments.find(|seg| *seg == text_root_key)?;
    for seg in segments {
        if let Some(digits) = seg.strip_prefix('b')
            && !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(index) = digits.parse::<usize>()
        {
            return Some(index);
        }
        if seg
            .strip_prefix('g')
            .or_else(|| seg.strip_prefix('c'))
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        return None;
    }
    None
}

impl Window {
    /// Whether `textSelection.plainText` is configured to copy Markdown source rather than visible
    /// rendered text.
    pub(crate) fn copies_markdown_selection(&self) -> bool {
        self.model.settings().text_selection.plain_text == TextSelectionPlainText::Markdown
    }

    /// Resolves the clipboard text for a Transcript text selection, honoring
    /// `textSelection.plainText`: returns visible text under `Visible`, and slices raw Markdown
    /// (retaining ```` ```mermaid ```` fences) for whole-block or multi-block selections inside a
    /// Markdown unit under `Markdown`.
    pub(crate) fn copy_selection_text(&self, selection: &rune::TextSelection) -> String {
        if !self.copies_markdown_selection() {
            return selection.text().to_owned();
        }
        self.markdown_selection_slice(selection)
            .unwrap_or_else(|| selection.text().to_owned())
    }

    fn markdown_selection_slice(&self, selection: &rune::TextSelection) -> Option<String> {
        let snapshot = self.model.open().snapshot()?;
        let mut unit_text_root: Option<&str> = None;
        let mut touched: Option<(usize, usize)> = None;

        for item in selection.texts().iter().filter(|t| t.is_selected()) {
            let root = item.path().split('/').find(|seg| seg.ends_with("-text"))?;
            match unit_text_root {
                None => unit_text_root = Some(root),
                Some(prev) if prev != root => return None,
                Some(_) => {}
            }
            let block = block_index_in_markdown_path(item.path(), root)?;
            touched = Some(match touched {
                None => (block, block),
                Some((first, last)) => (first.min(block), last.max(block)),
            });
        }

        let root = unit_text_root?;
        let (first, last) = touched?;
        let unit_key = root.strip_suffix("-text")?;

        // Single-block partial selection copies visible drawn text, matching `Markdown::copy_source`.
        if first == last
            && !selection
                .texts()
                .iter()
                .filter(|t| block_index_in_markdown_path(t.path(), root) == Some(first))
                .all(|t| t.is_whole() || t.is_empty())
        {
            return None;
        }

        let rendered_markdown = self.rendered_markdown_for_unit_key(snapshot, unit_key)?;
        let expected_blocks = rune_kit::markdown::parse_cached(rendered_markdown.as_ref()).len();
        if first == 0 && last + 1 >= expected_blocks && expected_blocks > 0 {
            return Some(rendered_markdown.trim_end().to_owned());
        }
        let blocks = top_level_block_ranges(rendered_markdown.as_ref(), expected_blocks)?;
        let start = blocks.get(first)?.start;
        let end = blocks.get(last)?.end;
        rendered_markdown
            .get(start..end)
            .map(|slice| slice.trim_end().to_owned())
    }

    /// Returns the exact Markdown string handed to `rune_kit::Markdown::new` for `unit_key`
    /// (applying `rewrite_unmatched_images` for Agent Messages just like `agent_message_view`),
    /// so `b{n}` block indices align 1-for-1 with the rendered tree.
    fn rendered_markdown_for_unit_key<'a>(
        &self,
        snapshot: &'a shaman_protocol::SessionSnapshot,
        unit_key: &str,
    ) -> Option<std::borrow::Cow<'a, str>> {
        for message in &snapshot.messages {
            if message.role != shaman_protocol::MessageRole::User
                && shaman_client_model::transcript::UnitKey::Message(message.id).to_string()
                    == unit_key
            {
                return Some(crate::pictures::markdown::rewrite_unmatched_images(
                    &message.content,
                    &message.pictures,
                ));
            }
        }
        for activity in &snapshot.activities {
            if let shaman_protocol::Activity::Reasoning { id, content, .. } = activity
                && shaman_client_model::transcript::UnitKey::Activity(*id).to_string() == unit_key
            {
                return Some(std::borrow::Cow::Borrowed(content.as_str()));
            }
        }
        None
    }

    /// Toggles one Mermaid diagram between rendered diagram and highlighted source.
    pub(crate) fn toggle_mermaid_source(&mut self, id: DiagramId) {
        self.mermaid.toggle(id);
    }

    /// Dispatches a semantic Mermaid command for an inline diagram (`diagram_frame` / `code_frame`).
    pub(crate) fn dispatch_mermaid_command(
        &mut self,
        command: SemanticCommandId,
        target: &MermaidTarget,
        tx: &mut Tx,
    ) {
        match command {
            SemanticCommandId::DiagramExpand => {
                self.open_mermaid_viewer(target.clone(), tx);
            }
            SemanticCommandId::DiagramSourceToggle => {
                if target.renderable {
                    self.toggle_mermaid_source(target.id.clone());
                }
            }
            SemanticCommandId::DiagramCopySource => {
                self.copy_mermaid_source(&target.source, false, tx);
            }
            SemanticCommandId::DiagramCopyImage => {
                if target.renderable {
                    self.copy_mermaid_image(&target.source, false, tx);
                }
            }
            SemanticCommandId::DiagramSaveSvg => {
                if target.renderable {
                    self.save_mermaid_svg(&target.source, &target.meta, false, tx);
                }
            }
            SemanticCommandId::DiagramSavePng => {
                if target.renderable {
                    self.save_mermaid_png(&target.source, &target.meta, false, tx);
                }
            }
            SemanticCommandId::DiagramViewerZoomIn => self.mermaid_viewer_zoom_in(tx),
            SemanticCommandId::DiagramViewerZoomOut => self.mermaid_viewer_zoom_out(tx),
            SemanticCommandId::DiagramViewerFit => self.mermaid_viewer_fit(tx),
            SemanticCommandId::DiagramViewerReset => self.mermaid_viewer_reset(tx),
            SemanticCommandId::DiagramViewerClose => self.close_mermaid_viewer(tx),
            _ => {}
        }
    }

    /// Dispatches a semantic Mermaid viewer command against the currently open expanded viewer
    /// (called from `Window::run_command` and viewer controls/shortcuts).
    pub(crate) fn dispatch_active_mermaid_viewer_command(
        &mut self,
        command: SemanticCommandId,
        tx: &mut Tx,
    ) -> bool {
        let Some(target) = self
            .mermaid
            .viewer
            .as_ref()
            .map(viewer::MermaidViewer::target)
        else {
            return false;
        };
        self.dispatch_mermaid_viewer_command(command, &target, tx);
        true
    }

    /// Dispatches a semantic Mermaid command while the expanded viewer is open.
    pub(crate) fn dispatch_mermaid_viewer_command(
        &mut self,
        command: SemanticCommandId,
        target: &MermaidTarget,
        tx: &mut Tx,
    ) {
        match command {
            SemanticCommandId::DiagramSourceToggle => {
                if let Some(viewer) = self.mermaid.viewer.as_mut() {
                    viewer.show_source = !viewer.show_source;
                }
            }
            SemanticCommandId::DiagramCopySource => {
                self.copy_mermaid_source(&target.source, true, tx);
            }
            SemanticCommandId::DiagramCopyImage => {
                self.copy_mermaid_image(&target.source, true, tx);
            }
            SemanticCommandId::DiagramSaveSvg => {
                self.save_mermaid_svg(&target.source, &target.meta, true, tx);
            }
            SemanticCommandId::DiagramSavePng => {
                self.save_mermaid_png(&target.source, &target.meta, true, tx);
            }
            SemanticCommandId::DiagramViewerZoomIn => self.mermaid_viewer_zoom_in(tx),
            SemanticCommandId::DiagramViewerZoomOut => self.mermaid_viewer_zoom_out(tx),
            SemanticCommandId::DiagramViewerFit => self.mermaid_viewer_fit(tx),
            SemanticCommandId::DiagramViewerReset => self.mermaid_viewer_reset(tx),
            SemanticCommandId::DiagramViewerClose => self.close_mermaid_viewer(tx),
            _ => {}
        }
    }

    /// Opens the secondary-press context menu for a Mermaid diagram (inline or inside the expanded
    /// viewer), using semantic command IDs for every menu entry.
    pub(crate) fn open_mermaid_context_menu(
        &mut self,
        press: PointerPress,
        target: MermaidTarget,
        in_viewer: bool,
        tx: &mut Tx,
    ) {
        let selected = tx
            .text_selection()
            .map(|selection| self.copy_selection_text(selection))
            .filter(|selected| !selected.is_empty());

        let showing_source = if in_viewer {
            self.mermaid.viewer.as_ref().is_some_and(|v| v.show_source)
        } else {
            self.mermaid.is_showing_source(&target.id)
        };
        let toggle_label = if showing_source {
            "Show diagram"
        } else {
            "Show source"
        };

        let mut menu = PopupMenu::new();
        if selected.is_some() {
            menu = menu
                .item(PopupItem::new(
                    crate::transcript::COPY.0,
                    crate::transcript::COPY.1,
                ))
                .separator();
        }
        if target.renderable {
            if !in_viewer {
                menu = menu.item(PopupItem::new(
                    SemanticCommandId::DiagramExpand.as_str(),
                    "Expand",
                ));
            }
            menu = menu
                .item(PopupItem::new(
                    SemanticCommandId::DiagramSourceToggle.as_str(),
                    toggle_label,
                ))
                .separator()
                .item(PopupItem::new(
                    SemanticCommandId::DiagramCopySource.as_str(),
                    "Copy source",
                ))
                .item(PopupItem::new(
                    SemanticCommandId::DiagramCopyImage.as_str(),
                    "Copy image",
                ))
                .separator()
                .item(PopupItem::new(
                    SemanticCommandId::DiagramSaveSvg.as_str(),
                    "Save as SVG",
                ))
                .item(PopupItem::new(
                    SemanticCommandId::DiagramSavePng.as_str(),
                    "Save as PNG",
                ));
            if in_viewer && !showing_source {
                menu = menu
                    .separator()
                    .item(PopupItem::new(
                        SemanticCommandId::DiagramViewerFit.as_str(),
                        "Fit to view",
                    ))
                    .item(PopupItem::new(
                        SemanticCommandId::DiagramViewerReset.as_str(),
                        "Reset zoom",
                    ));
            }
        } else {
            menu = menu.item(PopupItem::new(
                SemanticCommandId::DiagramCopySource.as_str(),
                "Copy source",
            ));
        }

        tx.popup_menu(menu, press, move |window: &mut Window, picked, tx| {
            let Some(id) = picked else {
                return;
            };
            if id == crate::transcript::COPY.0 {
                if let Some(copied) = selected.clone() {
                    window.services.clipboard.copy(tx, copied);
                }
                return;
            }
            let command = match id {
                id if id == SemanticCommandId::DiagramExpand.as_str() => {
                    SemanticCommandId::DiagramExpand
                }
                id if id == SemanticCommandId::DiagramSourceToggle.as_str() => {
                    SemanticCommandId::DiagramSourceToggle
                }
                id if id == SemanticCommandId::DiagramCopySource.as_str() => {
                    SemanticCommandId::DiagramCopySource
                }
                id if id == SemanticCommandId::DiagramCopyImage.as_str() => {
                    SemanticCommandId::DiagramCopyImage
                }
                id if id == SemanticCommandId::DiagramSaveSvg.as_str() => {
                    SemanticCommandId::DiagramSaveSvg
                }
                id if id == SemanticCommandId::DiagramSavePng.as_str() => {
                    SemanticCommandId::DiagramSavePng
                }
                id if id == SemanticCommandId::DiagramViewerFit.as_str() => {
                    SemanticCommandId::DiagramViewerFit
                }
                id if id == SemanticCommandId::DiagramViewerReset.as_str() => {
                    SemanticCommandId::DiagramViewerReset
                }
                _ => return,
            };
            if in_viewer {
                window.dispatch_mermaid_viewer_command(command, &target, tx);
            } else {
                window.dispatch_mermaid_command(command, &target, tx);
            }
        });
    }

    fn report_mermaid_feedback(
        &mut self,
        message: impl Into<String>,
        in_viewer: bool,
        assertive: bool,
        tx: &mut Tx,
    ) {
        let live = if assertive {
            LiveRegion::Assertive
        } else {
            LiveRegion::Polite
        };
        if in_viewer {
            self.set_mermaid_viewer_status(message, live, tx);
        } else {
            tx.announce(message, live);
        }
    }

    pub(crate) fn copy_mermaid_source(&mut self, source: &str, in_viewer: bool, tx: &mut Tx) {
        self.services.clipboard.copy(tx, source.to_owned());
        let msg = if in_viewer {
            "Copied source"
        } else {
            "Copied Mermaid source"
        };
        self.report_mermaid_feedback(msg, in_viewer, false, tx);
    }

    fn copy_mermaid_image(&mut self, source: &str, in_viewer: bool, tx: &mut Tx) {
        let form = self.mermaid.form();
        let styles = theme::styles(self.theme, form);
        match export::render_png(source, &styles.markdown, form.is_dark()) {
            Ok(png) => {
                self.services.clipboard.copy_image(tx, png);
                let msg = if in_viewer {
                    "Copied image"
                } else {
                    "Copied diagram image"
                };
                self.report_mermaid_feedback(msg, in_viewer, false, tx);
            }
            Err(err) => {
                self.report_mermaid_feedback(err, in_viewer, true, tx);
            }
        }
    }

    fn save_mermaid_svg(&mut self, source: &str, meta: &DiagramMeta, in_viewer: bool, tx: &mut Tx) {
        let form = self.mermaid.form();
        let styles = theme::styles(self.theme, form);
        match export::render_svg(source, &styles.markdown) {
            Ok(svg) => {
                let request = SaveFileRequest {
                    title: "Save diagram as SVG".to_owned(),
                    file_name: export::suggested_filename(meta, "svg"),
                    filter_name: "SVG image".to_owned(),
                    extension: "svg".to_owned(),
                };
                self.save_mermaid_bytes(request, svg.into_bytes(), in_viewer, tx);
            }
            Err(err) => {
                self.report_mermaid_feedback(short_reason(&err), in_viewer, true, tx);
            }
        }
    }

    fn save_mermaid_png(&mut self, source: &str, meta: &DiagramMeta, in_viewer: bool, tx: &mut Tx) {
        let form = self.mermaid.form();
        let styles = theme::styles(self.theme, form);
        match export::render_png(source, &styles.markdown, form.is_dark()) {
            Ok(png) => {
                let request = SaveFileRequest {
                    title: "Save diagram as PNG".to_owned(),
                    file_name: export::suggested_filename(meta, "png"),
                    filter_name: "PNG image".to_owned(),
                    extension: "png".to_owned(),
                };
                self.save_mermaid_bytes(request, png, in_viewer, tx);
            }
            Err(err) => {
                self.report_mermaid_feedback(err, in_viewer, true, tx);
            }
        }
    }

    fn save_mermaid_bytes(
        &mut self,
        request: SaveFileRequest,
        bytes: Vec<u8>,
        in_viewer: bool,
        tx: &mut Tx,
    ) {
        let immediate = self.services.save_file.save(
            tx,
            request,
            bytes,
            Box::new(move |window, outcome, tx| {
                window.finish_mermaid_save(outcome, in_viewer, tx);
            }),
        );
        if let Some(outcome) = immediate {
            self.finish_mermaid_save(outcome, in_viewer, tx);
        }
    }

    fn finish_mermaid_save(&mut self, outcome: SaveOutcome, in_viewer: bool, tx: &mut Tx) {
        match outcome {
            SaveOutcome::Saved(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("diagram");
                self.report_mermaid_feedback(format!("Saved {name}"), in_viewer, false, tx);
            }
            SaveOutcome::Cancelled => {}
            SaveOutcome::Failed(err) => {
                self.report_mermaid_feedback(
                    format!("Could not save diagram: {err}"),
                    in_viewer,
                    true,
                    tx,
                );
            }
        }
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
