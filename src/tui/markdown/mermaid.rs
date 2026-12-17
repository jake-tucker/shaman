//! Local Unicode rendering and Theme-mapped syntax highlighting for Mermaid
//! fenced code blocks in TUI Markdown surfaces (issue #1213).

use std::{
    collections::{HashMap, VecDeque},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, LazyLock, Mutex},
};

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use shaman_client_model::mermaid::{
    self as shared, DiagramMeta, TokenKind, first_header_token, metadata,
};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;

pub(super) use shared::is_mermaid_info;

/// Upper bound on Mermaid source bytes passed to `mmdflux` so pathological or
/// giant code fences never stall rendering.
const MAX_MERMAID_SOURCE_BYTES: usize = 64 * 1024;

/// Upper bound on Mermaid source bytes syntax-highlighted synchronously,
/// matching `syntax.rs`.
const MAX_HIGHLIGHT_BYTES: usize = 32 * 1024;

/// Maximum distinct Mermaid sources retained in the process-wide render cache.
const MAX_CACHE_ENTRIES: usize = 128;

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

/// Linear-time syntax highlighter for Mermaid source blocks using the shared
/// tokenizer and the active Theme's syntax roles, preserving exact per-line
/// byte contents for copy ranges.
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
    let mut spans = Vec::new();
    let mut cursor = 0usize;
    for token in shared::tokenize(line, line.len()) {
        if cursor < token.range.start {
            spans.push(Span::styled(
                line[cursor..token.range.start].to_owned(),
                flat_style,
            ));
        }
        let role = match token.kind {
            TokenKind::Comment => theme.syntax.comment.add_modifier(Modifier::ITALIC),
            TokenKind::String => theme.syntax.string,
            TokenKind::Operator => theme.syntax.operator,
            TokenKind::Number => theme.syntax.number,
            TokenKind::Type => theme.syntax.r#type.add_modifier(Modifier::BOLD),
            TokenKind::Keyword => theme.syntax.keyword.add_modifier(Modifier::ITALIC),
            TokenKind::Punctuation => theme.syntax.punctuation,
        };
        spans.push(Span::styled(
            line[token.range.clone()].to_owned(),
            flat_style.patch(role),
        ));
        cursor = token.range.end;
    }
    if cursor < line.len() {
        spans.push(Span::styled(line[cursor..].to_owned(), flat_style));
    }
    Line::from(spans)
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

    #[test]
    fn shared_mermaid_corpus_verifies_portable_subset_and_tui_fallbacks() {
        use shaman_client_model::mermaid::corpus;

        // 1. Every portable valid diagram must render as Unicode within a wide
        // terminal width and preserve its common diagram kind and semantic labels.
        for case in corpus::PORTABLE_VALID {
            match render_unicode(case.source, 120) {
                DiagramOutcome::Rendered { meta, lines } => {
                    assert_eq!(meta.kind, case.expected_kind, "case {}", case.id);
                    assert_eq!(
                        meta.title.as_deref(),
                        case.expected_title,
                        "case {}",
                        case.id
                    );
                    assert!(!lines.is_empty(), "case {} rendered empty", case.id);
                    let text = lines.join("\n");
                    assert!(
                        !text.contains('\x1b'),
                        "case {} leaked ANSI escapes:\n{text}",
                        case.id
                    );
                    for label in case.semantic_labels {
                        assert!(
                            text.contains(label),
                            "TUI mmdflux output for portable case {} missing label {label:?}:\n{text}",
                            case.id
                        );
                    }
                }
                DiagramOutcome::Fallback { reason } => {
                    panic!(
                        "portable corpus case {} must render in TUI mmdflux, fell back: {reason}",
                        case.id
                    );
                }
            }
        }

        // 2. Desktop-extended diagram families fall back cleanly on TUI with an
        // explicit unsupported-type reason.
        for case in corpus::DESKTOP_EXTENDED {
            match render_unicode(case.source, 120) {
                DiagramOutcome::Fallback { reason } => {
                    assert!(
                        reason.starts_with("Unsupported diagram type:"),
                        "desktop-extended case {} expected unsupported reason, got: {reason}",
                        case.id
                    );
                }
                DiagramOutcome::Rendered { lines, .. } => {
                    panic!(
                        "desktop-extended case {} unexpectedly rendered in mmdflux:\n{}",
                        case.id,
                        lines.join("\n")
                    );
                }
            }
        }

        // 3. Partial cases: assert mmdflux's exact deterministic behaviour for each.
        for case in corpus::PARTIAL {
            match case.id {
                "partial_styled_flowchart" => match render_unicode(case.source, 120) {
                    DiagramOutcome::Rendered { lines, .. } => {
                        let text = lines.join("\n");
                        for label in case.semantic_labels {
                            assert!(
                                text.contains(label),
                                "partial case {} missing label {label:?}:\n{text}",
                                case.id
                            );
                        }
                    }
                    DiagramOutcome::Fallback { reason } => {
                        panic!("partial styled flowchart unexpectedly fell back: {reason}");
                    }
                },
                "partial_unrecognized_statement" => match render_unicode(case.source, 120) {
                    DiagramOutcome::Rendered { lines, .. } => {
                        let text = lines.join("\n");
                        for label in case.semantic_labels {
                            assert!(
                                text.contains(label),
                                "partial unrecognized-statement case missing {label:?}:\n{text}"
                            );
                        }
                    }
                    DiagramOutcome::Fallback { reason } => {
                        panic!(
                            "mmdflux unexpectedly fell back on partial_unrecognized_statement: {reason}"
                        );
                    }
                },
                "partial_unclosed_stream_prefix" => match render_unicode(case.source, 120) {
                    DiagramOutcome::Fallback { reason } => {
                        assert!(
                            !reason.is_empty(),
                            "partial_unclosed_stream_prefix fallback must carry a reason"
                        );
                    }
                    DiagramOutcome::Rendered { lines, .. } => {
                        panic!(
                            "mmdflux unexpectedly rendered truncated line in partial_unclosed_stream_prefix:\n{}",
                            lines.join("\n")
                        );
                    }
                },
                other => panic!("unhandled partial corpus case: {other}"),
            }
        }

        // 4. Unsupported diagrams fall back cleanly with a short non-empty reason.
        for case in corpus::UNSUPPORTED {
            match render_unicode(case.source, 120) {
                DiagramOutcome::Fallback { reason } => {
                    assert!(
                        !reason.is_empty(),
                        "unsupported case {} must include a short reason",
                        case.id
                    );
                }
                DiagramOutcome::Rendered { lines, .. } => {
                    panic!(
                        "unsupported case {} must fall back, rendered:\n{}",
                        case.id,
                        lines.join("\n")
                    );
                }
            }
        }

        // 5. Oversized diagrams: wide LR flow falls back narrow and renders wide;
        // exercise all three oversized generators against mmdflux as well.
        for case in corpus::OVERSIZED {
            match render_unicode(case.source, 40) {
                DiagramOutcome::Fallback { reason } => {
                    assert!(
                        reason.contains("Too wide"),
                        "oversized case {} narrow fallback expected width reason, got: {reason}",
                        case.id
                    );
                }
                DiagramOutcome::Rendered { lines, .. } => {
                    panic!(
                        "oversized case {} should fall back at 40 cols, rendered:\n{}",
                        case.id,
                        lines.join("\n")
                    );
                }
            }
            match render_unicode(case.source, 180) {
                DiagramOutcome::Rendered { lines, .. } => {
                    let text = lines.join("\n");
                    for label in case.semantic_labels {
                        assert!(
                            text.contains(label),
                            "oversized case {} at wide width missing {label:?}:\n{text}",
                            case.id
                        );
                    }
                }
                DiagramOutcome::Fallback { reason } => {
                    panic!(
                        "oversized case {} should render at 180 cols: {reason}",
                        case.id
                    );
                }
            }
        }

        // >400-item vertical flowchart: under 64 KiB and narrow enough for 80 cols in mmdflux.
        match render_unicode(&corpus::oversized_item_limit_flowchart(), 80) {
            DiagramOutcome::Rendered { lines, .. } => {
                let text = lines.join("\n");
                assert!(
                    text.contains("Step 0") && text.contains("Step 410"),
                    "410-node vertical flowchart should preserve start/end labels in mmdflux"
                );
            }
            DiagramOutcome::Fallback { reason } => {
                panic!("mmdflux fell back on oversized_item_limit_flowchart: {reason}");
            }
        }

        // 10-level nested subgraph flowchart: too wide for narrow terminals (40 cols)
        // and renders cleanly when terminal is wide enough (120 cols).
        let deep_source = corpus::oversized_nesting_depth_flowchart();
        match render_unicode(&deep_source, 40) {
            DiagramOutcome::Fallback { reason } => {
                assert!(
                    reason.contains("Too wide"),
                    "deeply nested flowchart at 40 cols expected width fallback, got: {reason}"
                );
            }
            DiagramOutcome::Rendered { lines, .. } => {
                panic!(
                    "deeply nested flowchart unexpectedly fit in 40 cols:\n{}",
                    lines.join("\n")
                );
            }
        }
        match render_unicode(&deep_source, 120) {
            DiagramOutcome::Rendered { lines, .. } => {
                let text = lines.join("\n");
                assert!(
                    text.contains("Deep") && text.contains("Node"),
                    "deeply nested flowchart at 120 cols missing inner labels:\n{text}"
                );
            }
            DiagramOutcome::Fallback { reason } => {
                panic!("deeply nested flowchart at 120 cols fell back: {reason}");
            }
        }

        // >64 KiB source hits TUI's MAX_MERMAID_SOURCE_BYTES cap immediately.
        match render_unicode(&corpus::oversized_source_bytes_flowchart(), 120) {
            DiagramOutcome::Fallback { reason } => {
                assert_eq!(reason, "Diagram is too large to render");
            }
            DiagramOutcome::Rendered { .. } => {
                panic!("source exceeding 64 KiB must fall back");
            }
        }
    }
}
