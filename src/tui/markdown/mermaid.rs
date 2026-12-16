//! Local Unicode rendering, metadata extraction, and syntax highlighting for
//! Mermaid fenced code blocks in TUI Markdown surfaces (issue #1213).

use std::{
    collections::{HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, LazyLock, Mutex},
};

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

/// Upper bound on Mermaid source bytes passed to `mmdflux` so pathological or
/// giant code fences never stall rendering.
const MAX_MERMAID_SOURCE_BYTES: usize = 64 * 1024;

/// Upper bound on Mermaid source bytes syntax-highlighted synchronously,
/// matching `syntax.rs`.
const MAX_HIGHLIGHT_BYTES: usize = 32 * 1024;

/// Maximum distinct Mermaid sources retained in the process-wide render cache.
const MAX_CACHE_ENTRIES: usize = 128;

/// Whether a fenced code block's info string names Mermaid (case-insensitive
/// first token, matching Markdown fence conventions).
pub(super) fn is_mermaid_info(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case("mermaid"))
}

/// Human-readable diagram type and optional title extracted from Mermaid source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DiagramMeta {
    pub(super) kind: &'static str,
    pub(super) title: Option<String>,
}

impl DiagramMeta {
    /// Reader-facing label combining diagram type and title when present
    /// (e.g. `"Flowchart: Request flow"`), or type alone (`"Flowchart"`).
    pub(super) fn label(&self) -> String {
        match &self.title {
            Some(title) if !title.is_empty() => format!("{}: {title}", self.kind),
            _ => self.kind.to_owned(),
        }
    }
}

/// Outcome of attempting to render a complete Mermaid fence into Unicode lines
/// within an available terminal content width.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DiagramOutcome {
    Rendered {
        meta: DiagramMeta,
        lines: Vec<String>,
    },
    Fallback {
        reason: String,
    },
}

#[derive(Clone, Debug)]
struct CachedDiagram {
    lines: Vec<String>,
    width: usize,
}

#[derive(Clone, Debug)]
enum CacheEntry {
    Rendered(Arc<CachedDiagram>),
    Failed(String),
}

#[derive(Default)]
struct RenderCache {
    entries: HashMap<String, CacheEntry>,
    order: VecDeque<String>,
}

impl RenderCache {
    fn get(&self, source: &str) -> Option<CacheEntry> {
        self.entries.get(source).cloned()
    }

    fn insert(&mut self, source: String, entry: CacheEntry) {
        if let Some(existing) = self.entries.get_mut(&source) {
            *existing = entry;
            return;
        }
        if self.order.len() >= MAX_CACHE_ENTRIES
            && let Some(evicted) = self.order.pop_front()
        {
            self.entries.remove(&evicted);
        }
        self.order.push_back(source.clone());
        self.entries.insert(source, entry);
    }
}

static RENDER_CACHE: LazyLock<Mutex<RenderCache>> = LazyLock::new(Mutex::default);

/// Renders a complete Mermaid fence as Unicode text via `mmdflux` when the
/// syntax is supported and the resulting drawing fits within `max_width`.
/// Falls back with a short reader-facing reason otherwise.
pub(super) fn render_unicode(source: &str, max_width: u16) -> DiagramOutcome {
    let meta = metadata(source);
    let entry = cached_render(source);
    match entry {
        CacheEntry::Failed(reason) => DiagramOutcome::Fallback { reason },
        CacheEntry::Rendered(diagram) => {
            let available = usize::from(max_width);
            if available == 0 || diagram.width > available {
                DiagramOutcome::Fallback {
                    reason: format!("Too wide to fit ({} cols)", diagram.width),
                }
            } else {
                DiagramOutcome::Rendered {
                    meta,
                    lines: diagram.lines.clone(),
                }
            }
        }
    }
}

fn cached_render(source: &str) -> CacheEntry {
    if let Ok(cache) = RENDER_CACHE.lock()
        && let Some(entry) = cache.get(source)
    {
        return entry;
    }
    let computed = compute_render(source);
    if let Ok(mut cache) = RENDER_CACHE.lock() {
        cache.insert(source.to_owned(), computed.clone());
    }
    computed
}

fn compute_render(source: &str) -> CacheEntry {
    if source.len() > MAX_MERMAID_SOURCE_BYTES {
        return CacheEntry::Failed("Diagram is too large to render".to_owned());
    }
    if source.trim().is_empty() {
        return CacheEntry::Failed("Diagram source is empty".to_owned());
    }
    let registry = mmdflux::builtins::default_registry();
    if registry.detect(source).is_none() {
        return CacheEntry::Failed(unsupported_reason(source));
    }
    let config = mmdflux::RenderConfig::default();
    let rendered = catch_unwind(AssertUnwindSafe(|| {
        mmdflux::render_diagram(source, mmdflux::OutputFormat::Text, &config)
    }));
    match rendered {
        Ok(Ok(text)) => {
            let lines = normalize_rendered_lines(&text);
            if lines.is_empty() {
                CacheEntry::Failed("Could not render diagram".to_owned())
            } else {
                let width = lines.iter().map(|line| line.width()).max().unwrap_or(0);
                CacheEntry::Rendered(Arc::new(CachedDiagram { lines, width }))
            }
        }
        Ok(Err(error)) => CacheEntry::Failed(short_error_reason(&error.message)),
        Err(_) => CacheEntry::Failed("Could not render diagram".to_owned()),
    }
}

fn normalize_rendered_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| {
            line.trim_end()
                .chars()
                .filter(|ch| !ch.is_control() && *ch != '\u{7f}')
                .collect::<String>()
        })
        .collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

fn unsupported_reason(source: &str) -> String {
    match first_header_token(source) {
        Some(header) if !header.is_empty() => format!("Unsupported diagram type: {header}"),
        _ => "Unsupported diagram syntax".to_owned(),
    }
}

fn short_error_reason(message: &str) -> String {
    let first_line = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let cleaned = first_line
        .strip_prefix("parse error:")
        .map(str::trim)
        .unwrap_or(first_line);
    if cleaned.is_empty() {
        return "Could not render diagram".to_owned();
    }
    if cleaned.eq_ignore_ascii_case("unknown diagram type") {
        return "Unsupported diagram syntax".to_owned();
    }
    let sanitized: String = cleaned
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '\u{7f}')
        .take(72)
        .collect();
    if sanitized.is_empty() {
        "Could not parse diagram".to_owned()
    } else if first_line.starts_with("parse error:") {
        format!("Could not parse diagram: {sanitized}")
    } else {
        sanitized
    }
}

fn first_header_token(source: &str) -> Option<String> {
    let cleaned = cleaned_non_comment_lines(source);
    let idx = skip_frontmatter(&cleaned);
    let header_line = cleaned.get(idx).copied()?;
    let (word, _) = header_line
        .split_once(|c: char| c.is_whitespace() || c == ';')
        .unwrap_or((header_line, ""));
    let word = word.trim_end_matches(':');
    let safe: String = word
        .chars()
        .filter(|ch| !ch.is_control() && *ch != '\u{7f}')
        .take(32)
        .collect();
    (!safe.is_empty()).then_some(safe)
}

fn cleaned_non_comment_lines(source: &str) -> Vec<&str> {
    let mut in_directive = false;
    let mut cleaned_lines = Vec::new();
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
    cleaned_lines
}

fn skip_frontmatter(cleaned_lines: &[&str]) -> usize {
    if cleaned_lines.first().copied() != Some("---") {
        return 0;
    }
    let mut idx = 1;
    while idx < cleaned_lines.len() {
        let line = cleaned_lines[idx];
        idx += 1;
        if line == "---" {
            break;
        }
    }
    idx
}

/// Extracts diagram type and title from Mermaid source, handling YAML front
/// matter, comments/directives, body `title` lines, inline `pie title`,
/// `accTitle`, and C4 `Title(...)`.
pub(super) fn metadata(source: &str) -> DiagramMeta {
    let cleaned_lines = cleaned_non_comment_lines(source);
    let mut fm_title = None;
    let mut idx = 0;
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
    let kind = known_diagram_kind(header_word).unwrap_or("Mermaid diagram");

    let mut body_title = None;
    let mut acc_title = None;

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
        for byte in line.bytes() {
            match byte {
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

/// Linear-time syntax highlighter for Mermaid source blocks using the active
/// Theme's syntax roles, preserving exact per-line byte contents for copy ranges.
pub(super) fn highlight(content: &str, theme: &Theme, flat_style: Style) -> Vec<Line<'static>> {
    if content.len() > MAX_HIGHLIGHT_BYTES {
        return super::syntax::flat_lines(content, flat_style);
    }
    let mut lines = Vec::new();
    for line in content.split_terminator('\n') {
        if line.is_empty() {
            lines.push(Line::default());
        } else {
            lines.push(highlight_line(line, theme, flat_style));
        }
    }
    lines
}

fn highlight_line(line: &str, theme: &Theme, flat_style: Style) -> Line<'static> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut plain_start = 0usize;
    let mut i = 0usize;

    let flush_plain = |spans: &mut Vec<Span<'static>>, from: usize, to: usize| {
        if from < to {
            spans.push(Span::styled(line[from..to].to_owned(), flat_style));
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        // Line comments (`%% ...`) and directives (`%%{...}%%`)
        if b == b'%' && bytes.get(i + 1) == Some(&b'%') {
            flush_plain(&mut spans, plain_start, i);
            let start = i;
            if bytes.get(i + 2) == Some(&b'{') {
                if let Some(rel) = line[i + 3..].find("}%%") {
                    i = i + 3 + rel + 3;
                } else {
                    i = bytes.len();
                }
            } else {
                i = bytes.len();
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                flat_style.patch(theme.syntax.comment.add_modifier(Modifier::ITALIC)),
            ));
            plain_start = i;
            continue;
        }
        // Double-quoted strings
        if b == b'"' {
            flush_plain(&mut spans, plain_start, i);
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
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                flat_style.patch(theme.syntax.string),
            ));
            plain_start = i;
            continue;
        }
        // Backtick strings
        if b == b'`' {
            flush_plain(&mut spans, plain_start, i);
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                flat_style.patch(theme.syntax.string),
            ));
            plain_start = i;
            continue;
        }
        // Front matter delimiter `---` alone on its line
        if i == 0 && line == "---" {
            spans.push(Span::styled(
                line.to_owned(),
                flat_style.patch(theme.syntax.punctuation),
            ));
            return Line::from(spans);
        }
        // Arrows and connectors
        if let Some(len) = arrow_len(&line[i..]) {
            flush_plain(&mut spans, plain_start, i);
            spans.push(Span::styled(
                line[i..i + len].to_owned(),
                flat_style.patch(theme.syntax.operator),
            ));
            i += len;
            plain_start = i;
            continue;
        }
        // Numbers
        if b.is_ascii_digit()
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
        {
            flush_plain(&mut spans, plain_start, i);
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit()
                    || matches!(bytes[i], b'.' | b'%' | b'-' if bytes.get(i + 1).is_some_and(u8::is_ascii_digit)))
            {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_owned(),
                flat_style.patch(theme.syntax.number),
            ));
            plain_start = i;
            continue;
        }
        // Identifiers / keywords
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
            let word = &line[start..i];
            let style = if known_diagram_kind(word).is_some() {
                Some(flat_style.patch(theme.syntax.r#type.add_modifier(Modifier::BOLD)))
            } else if is_mermaid_keyword(word) {
                Some(flat_style.patch(theme.syntax.keyword.add_modifier(Modifier::ITALIC)))
            } else {
                None
            };
            if let Some(style) = style {
                flush_plain(&mut spans, plain_start, start);
                spans.push(Span::styled(word.to_owned(), style));
                plain_start = i;
            }
            continue;
        }
        // Brackets and delimiters
        if matches!(
            b,
            b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'|' | b':' | b';'
        ) {
            flush_plain(&mut spans, plain_start, i);
            spans.push(Span::styled(
                line[i..i + 1].to_owned(),
                flat_style.patch(theme.syntax.punctuation),
            ));
            i += 1;
            plain_start = i;
            continue;
        }
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    flush_plain(&mut spans, plain_start, bytes.len());
    Line::from(spans)
}

fn arrow_len(rest: &str) -> Option<usize> {
    const OPS: &[&str] = &[
        "<<-->>", "<<->>", "-.->", "<-->", "-->>", "..|>", "<|--", "||--o{", "}|..|{", "||--|{",
        "}o--||", "--x", "--o", "->>", "-->", "---", "-.-", "==>", "===", "~~~", "..>", "*--",
        "o--", ":::", "->", "-x", "-)", "--)",
    ];
    OPS.iter()
        .find(|op| rest.starts_with(**op))
        .map(|op| op.len())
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
            | "showData"
            | "style"
            | "classDef"
            | "linkStyle"
            | "click"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_flow_sequence_state_and_class_diagrams_as_unicode() {
        let cases = [
            ("Flowchart", "flowchart TD\n  A[Start] --> B[Finish]\n"),
            (
                "Sequence diagram",
                "sequenceDiagram\n  Alice->>Bob: Hello\n  Bob-->>Alice: Hi\n",
            ),
            (
                "State diagram",
                "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Active\n",
            ),
            (
                "Class diagram",
                "classDiagram\n  Animal <|-- Duck\n  Animal : +int age\n",
            ),
        ];
        for (expected_kind, source) in cases {
            match render_unicode(source, 80) {
                DiagramOutcome::Rendered { meta, lines } => {
                    assert_eq!(meta.kind, expected_kind, "{source}");
                    assert!(!lines.is_empty(), "{source}");
                    let max_width = lines.iter().map(|line| line.width()).max().unwrap_or(0);
                    assert!(max_width <= 80, "{source}: width {max_width}");
                    assert!(
                        lines.iter().all(|line| !line.contains('\x1b')),
                        "Unicode output must not emit ANSI escapes: {lines:?}"
                    );
                }
                DiagramOutcome::Fallback { reason } => {
                    panic!("expected {expected_kind} to render at width 80, fell back: {reason}");
                }
            }
        }
    }

    #[test]
    fn oversized_diagram_falls_back_narrow_and_renders_when_wide() {
        let wide_flow = "flowchart LR\n  A[Ingress Gateway] --> B[Authentication Service] --> C[Session Store] --> D[Renderer]\n";
        match render_unicode(wide_flow, 30) {
            DiagramOutcome::Fallback { reason } => {
                assert!(
                    reason.contains("Too wide"),
                    "expected width fallback reason, got: {reason}"
                );
            }
            DiagramOutcome::Rendered { lines, .. } => {
                panic!(
                    "expected wide flow to fall back at width 30, got:\n{}",
                    lines.join("\n")
                );
            }
        }
        match render_unicode(wide_flow, 160) {
            DiagramOutcome::Rendered { meta, lines } => {
                assert_eq!(meta.kind, "Flowchart");
                let text = lines.join("\n");
                assert!(text.contains("Ingress Gateway"));
                assert!(text.contains("Renderer"));
            }
            DiagramOutcome::Fallback { reason } => {
                panic!("expected wide flow to render at width 160, fell back: {reason}");
            }
        }
    }

    #[test]
    fn unsupported_empty_and_mmds_json_fall_back_with_reasons() {
        match render_unicode("pie title Share\n  \"A\" : 60\n  \"B\" : 40\n", 80) {
            DiagramOutcome::Fallback { reason } => {
                assert_eq!(reason, "Unsupported diagram type: pie");
            }
            DiagramOutcome::Rendered { .. } => panic!("pie is unsupported by mmdflux"),
        }

        match render_unicode("kanban\n  Todo\n", 80) {
            DiagramOutcome::Fallback { reason } => {
                assert_eq!(reason, "Unsupported diagram type: kanban");
            }
            DiagramOutcome::Rendered { .. } => panic!("kanban is unsupported by mmdflux"),
        }

        match render_unicode("   \n\n", 80) {
            DiagramOutcome::Fallback { reason } => {
                assert_eq!(reason, "Diagram source is empty");
            }
            DiagramOutcome::Rendered { .. } => panic!("empty source must fall back"),
        }

        let mmds = r#"{"version":1,"profiles":["mmds-core-v1"],"metadata":{"diagram_type":"flowchart"},"nodes":[],"edges":[]}"#;
        match render_unicode(mmds, 80) {
            DiagramOutcome::Fallback { .. } => {}
            DiagramOutcome::Rendered { .. } => {
                panic!("MMDS JSON inside a mermaid fence must not render as a diagram");
            }
        }
    }

    #[test]
    fn highlight_preserves_exact_line_text_and_applies_syntax_styles() {
        let theme = Theme::system();
        let source = "%% comment\nflowchart TD\n  A[\"Start\"] --> B\n";
        let lines = highlight(source, &theme, theme.markdown.code_block);
        let texts: Vec<String> = lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();
        assert_eq!(
            texts,
            vec!["%% comment", "flowchart TD", "  A[\"Start\"] --> B"]
        );
        assert_eq!(lines[0].spans[0].style.fg, theme.syntax.comment.fg);
        assert_eq!(lines[1].spans[0].style.fg, theme.syntax.r#type.fg);
    }
}
