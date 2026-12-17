//! Mermaid diagram preparation for thin clients: metadata, syntax tokens,
//! complexity limits, and every reader-facing word Swift presents.
//!
//! All parsing heuristics and syntax tokenization reuse
//! `shaman_client_model::mermaid` directly so iOS stays in lockstep with
//! desktop and TUI without porting logic into Swift.

use shaman_client_model::mermaid::{self, TokenKind};

/// Maximum Mermaid source length tokenized for syntax highlighting, matching
/// desktop's `MAX_HIGHLIGHT_BYTES`.
pub(crate) const MAX_HIGHLIGHT_BYTES: usize = 64 * 1024;

/// Maximum Mermaid source size allowed to attempt native rendering, matching
/// MermaidKit's `MermaidParser.maxTextSize` (50 KB).
pub(crate) const MAX_SOURCE_BYTES: usize = 50_000;

/// Maximum body statement/item count allowed before falling back to readable
/// source, matching desktop Rune's default 400-item complexity limit.
pub(crate) const MAX_COMPLEXITY_ITEMS: usize = 400;

/// Maximum block/subgraph nesting depth allowed before falling back to
/// readable source, matching desktop Rune's default 8-level limit.
pub(crate) const MAX_NESTING_DEPTH: usize = 8;

/// Semantic syntax token kind for Mermaid source highlighting, mirroring
/// `shaman_client_model::mermaid::TokenKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MermaidTokenKind {
    Comment,
    String,
    Operator,
    Number,
    Type,
    Keyword,
    Punctuation,
}

impl From<TokenKind> for MermaidTokenKind {
    fn from(kind: TokenKind) -> Self {
        match kind {
            TokenKind::Comment => Self::Comment,
            TokenKind::String => Self::String,
            TokenKind::Operator => Self::Operator,
            TokenKind::Number => Self::Number,
            TokenKind::Type => Self::Type,
            TokenKind::Keyword => Self::Keyword,
            TokenKind::Punctuation => Self::Punctuation,
        }
    }
}

/// One syntax-highlighted byte span within a [`MermaidDiagram::source`].
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MermaidToken {
    /// Inclusive UTF-8 byte offset within `source`.
    pub start: u32,
    /// Exclusive UTF-8 byte offset within `source`.
    pub end: u32,
    pub kind: MermaidTokenKind,
}

/// Reader-facing words for Mermaid diagrams on thin clients, owned by the core
/// so Swift never authors transcript prose or fallback reasons.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MermaidWords {
    pub show_source: String,
    pub show_diagram: String,
    pub show_source_hint: String,
    pub show_diagram_hint: String,
    pub expand: String,
    pub expand_hint: String,
    pub back_to_message: String,
    pub more_actions: String,
    pub copy_source: String,
    pub copy_image: String,
    pub copy_markdown: String,
    pub share_svg: String,
    pub share_png: String,
    pub zoom_in: String,
    pub zoom_out: String,
    pub fit: String,
    pub reset: String,
    pub pan_left: String,
    pub pan_right: String,
    pub pan_up: String,
    pub pan_down: String,
    pub copied_source: String,
    pub copied_image: String,
    pub copied_markdown: String,
    pub shared_svg: String,
    pub shared_png: String,
    pub copy_image_failed: String,
    pub share_svg_failed: String,
    pub share_png_failed: String,
    pub share_failed: String,
    pub viewer_hint: String,
    pub partial_note: String,
    pub could_not_render: String,
    pub could_not_parse: String,
    pub unsupported_type: String,
    pub too_large: String,
    pub empty_source: String,
    pub no_drawable_items: String,
}

impl MermaidWords {
    pub(crate) fn new() -> Self {
        Self {
            show_source: "Show source".to_owned(),
            show_diagram: "Show diagram".to_owned(),
            show_source_hint: "Shows the Mermaid source text".to_owned(),
            show_diagram_hint: "Switches back to the rendered diagram".to_owned(),
            expand: "Expand".to_owned(),
            expand_hint: "Opens the diagram in a full viewer with pan, zoom and sharing".to_owned(),
            back_to_message: "Back to message".to_owned(),
            more_actions: "Diagram actions".to_owned(),
            copy_source: "Copy source".to_owned(),
            copy_image: "Copy image".to_owned(),
            copy_markdown: "Copy Markdown".to_owned(),
            share_svg: "Share as SVG".to_owned(),
            share_png: "Share as PNG".to_owned(),
            zoom_in: "Zoom in".to_owned(),
            zoom_out: "Zoom out".to_owned(),
            fit: "Fit".to_owned(),
            reset: "Reset".to_owned(),
            pan_left: "Pan left".to_owned(),
            pan_right: "Pan right".to_owned(),
            pan_up: "Pan up".to_owned(),
            pan_down: "Pan down".to_owned(),
            copied_source: "Copied source".to_owned(),
            copied_image: "Copied image".to_owned(),
            copied_markdown: "Copied Markdown".to_owned(),
            shared_svg: "Shared SVG".to_owned(),
            shared_png: "Shared PNG".to_owned(),
            copy_image_failed: "Could not render diagram image to copy".to_owned(),
            share_svg_failed: "Could not prepare SVG to share".to_owned(),
            share_png_failed: "Could not prepare PNG to share".to_owned(),
            share_failed: "Could not share diagram".to_owned(),
            viewer_hint: "Drag to pan, pinch to zoom, or use the controls below".to_owned(),
            partial_note: "Some lines were skipped; show source to inspect.".to_owned(),
            could_not_render: "Could not render diagram".to_owned(),
            could_not_parse: "Could not parse diagram".to_owned(),
            unsupported_type: "Unsupported diagram type".to_owned(),
            too_large: "Diagram is too large to render".to_owned(),
            empty_source: "Diagram source is empty".to_owned(),
            no_drawable_items: "Diagram has no drawable items".to_owned(),
        }
    }
}

/// What thin clients say on Mermaid diagram chrome and fallback banners.
#[uniffi::export]
pub fn mermaid_words() -> MermaidWords {
    MermaidWords::new()
}

/// Reader-facing reason when a diagram header names an unsupported type.
#[uniffi::export]
pub fn mermaid_unsupported_reason(header: &str) -> String {
    let trimmed = header.trim();
    if trimmed.is_empty() {
        MermaidWords::new().unsupported_type
    } else {
        format!("Unsupported diagram type: {trimmed}")
    }
}

/// Reader-facing reason when a diagram fails to parse at a specific 1-based line.
#[uniffi::export]
pub fn mermaid_parse_error_on_line(line: u32) -> String {
    format!("Could not parse diagram (line {line})")
}

/// Reader-facing zoom percentage readout for the expanded Mermaid viewer.
#[uniffi::export]
pub fn mermaid_zoom_percent(zoom_percent: i32) -> String {
    format!("{zoom_percent}%")
}

/// Reader-facing accessibility value for the expanded Mermaid viewer canvas,
/// combining zoom percentage, pan offset, and diagram description.
#[uniffi::export]
pub fn mermaid_viewport_description(
    zoom_percent: i32,
    offset_x: i32,
    offset_y: i32,
    alt_text: &str,
) -> String {
    let trimmed = alt_text.trim();
    if trimmed.is_empty() {
        format!("{zoom_percent}%, offset {offset_x}, {offset_y}")
    } else {
        format!("{zoom_percent}%, offset {offset_x}, {offset_y}. {trimmed}")
    }
}

/// Finished Mermaid diagram model prepared by the core for a completed
/// `mermaid` fenced code block.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MermaidDiagram {
    /// Raw Mermaid source with outer fence and container prefixes removed.
    pub source: String,
    /// Human-readable diagram family name (e.g. `"Flowchart"`).
    pub kind: String,
    /// First non-comment, non-frontmatter header token (e.g. `"flowchart"`),
    /// used when reporting an unsupported diagram type.
    pub header_token: Option<String>,
    /// Optional diagram title from frontmatter, `accTitle`, or body `title`.
    pub title: Option<String>,
    /// Accessible name combining kind and optional title.
    pub accessible_name: String,
    /// Reader-facing accessibility label for the inline Expand button.
    pub expand_label: String,
    /// Reader-facing accessibility label for the inline Diagram actions menu.
    pub more_actions_label: String,
    /// Reader-facing viewer navigation title while showing source text.
    pub source_heading: String,
    /// Suggested filename for SVG export (e.g. `"request-flow.svg"`).
    pub svg_filename: String,
    /// Suggested filename for PNG export (e.g. `"request-flow.png"`).
    pub png_filename: String,
    /// Pre-tokenized syntax spans (UTF-8 byte offsets into `source`).
    pub tokens: Vec<MermaidToken>,
    /// When present, the core already determined this diagram must fall back to
    /// readable source rather than attempt rendering.
    pub fallback_reason: Option<String>,
}

/// Prepares a completed Mermaid fenced block's source into a finished
/// [`MermaidDiagram`] with metadata, syntax tokens, and pre-render checks.
#[uniffi::export]
pub fn prepare_mermaid_diagram(source: &str) -> MermaidDiagram {
    let trimmed = source.trim_end_matches(['\n', '\r']);
    let words = MermaidWords::new();
    let meta = mermaid::metadata(trimmed);
    let header_token = mermaid::first_header_token(trimmed);
    let kind = if meta.kind == "Mermaid diagram" {
        header_token
            .as_deref()
            .and_then(mermaidkit_extra_kind)
            .unwrap_or(meta.kind)
    } else {
        meta.kind
    };
    let accessible_name = match meta.title.as_deref().filter(|title| !title.is_empty()) {
        Some(title) => format!("{kind}: {title}"),
        None => kind.to_owned(),
    };
    let expand_label = format!("{}, {accessible_name}", words.expand);
    let more_actions_label = format!("{}, {accessible_name}", words.more_actions);
    let source_heading = format!("{accessible_name} · source");
    let svg_filename = mermaid::suggested_filename(meta.title.as_deref(), kind, "svg");
    let png_filename = mermaid::suggested_filename(meta.title.as_deref(), kind, "png");
    let tokens = mermaid::tokenize(trimmed, MAX_HIGHLIGHT_BYTES)
        .into_iter()
        .filter_map(|token| {
            let start = u32::try_from(token.range.start).ok()?;
            let end = u32::try_from(token.range.end).ok()?;
            Some(MermaidToken {
                start,
                end,
                kind: token.kind.into(),
            })
        })
        .collect();
    let fallback_reason = pre_render_fallback_reason(trimmed, header_token.as_deref());

    MermaidDiagram {
        source: trimmed.to_owned(),
        kind: kind.to_owned(),
        header_token,
        title: meta.title,
        accessible_name,
        expand_label,
        more_actions_label,
        source_heading,
        svg_filename,
        png_filename,
        tokens,
        fallback_reason,
    }
}

/// Additional MermaidKit-supported diagram kinds beyond the shared table in
/// `shaman_client_model::mermaid` (which keeps `"kanban"` as `"Mermaid diagram"`
/// for desktop/TUI unsupported-corpus tests).
fn mermaidkit_extra_kind(header: &str) -> Option<&'static str> {
    match header {
        "classDiagram-v2" => Some("Class diagram"),
        "kanban" => Some("Kanban board"),
        "packet-beta" | "packet" => Some("Packet diagram"),
        "radar-beta" | "radar" => Some("Radar chart"),
        "treemap-beta" | "treemap" => Some("Treemap"),
        "treeView-beta" | "treeView" => Some("Tree view"),
        "venn-beta" | "venn" => Some("Venn diagram"),
        "cynefin-beta" | "cynefin" => Some("Cynefin diagram"),
        "wardley-beta" | "wardley" => Some("Wardley map"),
        "ishikawa-beta" | "ishikawa" => Some("Fishbone diagram"),
        "eventmodeling" => Some("Event model"),
        "swimlane-beta" | "swimlane" => Some("Swimlane diagram"),
        "zenuml" => Some("ZenUML sequence diagram"),
        "architecture-beta" | "architecture" => Some("Architecture diagram"),
        _ => None,
    }
}

fn pre_render_fallback_reason(source: &str, header_token: Option<&str>) -> Option<String> {
    let words = MermaidWords::new();
    let Some((header_line, body_lines)) = mermaid::header_and_body_lines(source) else {
        return Some(words.empty_source);
    };
    if source.len() > MAX_SOURCE_BYTES {
        return Some(words.too_large);
    }

    let header_word = header_token.unwrap_or("");
    let mut depth: usize = 0;
    let mut max_depth: usize = 0;
    let mut statement_count: usize = 0;
    let mut drawable_body_lines: usize = 0;
    let mut in_acc_descr_block = false;

    for trimmed in body_lines {
        if in_acc_descr_block {
            if trimmed.contains('}') {
                in_acc_descr_block = false;
            }
            continue;
        }
        if trimmed.starts_with("accDescr") && trimmed.contains('{') && !trimmed.contains('}') {
            in_acc_descr_block = true;
            continue;
        }
        let first_word = trimmed.split_whitespace().next().unwrap_or("");
        if is_accessibility_or_meta_line(trimmed, first_word) {
            continue;
        }
        if trimmed == "end" || trimmed == "}" {
            depth = depth.saturating_sub(1);
            continue;
        }

        drawable_body_lines += 1;

        if is_nesting_opener(header_word, trimmed, first_word) {
            depth += 1;
            max_depth = max_depth.max(depth);
            if max_depth > MAX_NESTING_DEPTH {
                return Some(format!(
                    "Diagram exceeds maximum nesting depth ({MAX_NESTING_DEPTH})"
                ));
            }
        }

        if !is_style_directive(first_word) {
            statement_count += 1;
            if statement_count > MAX_COMPLEXITY_ITEMS {
                return Some(format!(
                    "Diagram exceeds limit of {MAX_COMPLEXITY_ITEMS} items"
                ));
            }
        }
    }

    if drawable_body_lines == 0 && !header_line.contains(';') {
        return Some(words.no_drawable_items);
    }

    None
}

fn is_accessibility_or_meta_line(trimmed: &str, first_word: &str) -> bool {
    trimmed.starts_with("accTitle")
        || trimmed.starts_with("accDescr")
        || matches!(first_word, "direction")
}

fn is_style_directive(first_word: &str) -> bool {
    matches!(
        first_word,
        "classDef" | "class" | "style" | "linkStyle" | "click"
    )
}

fn is_nesting_opener(header_word: &str, trimmed: &str, first_word: &str) -> bool {
    let keyword_opener = match header_word {
        "flowchart" | "graph" => first_word == "subgraph",
        "sequenceDiagram" | "zenuml" => matches!(
            first_word,
            "loop" | "alt" | "opt" | "par" | "critical" | "break" | "rect" | "box"
        ),
        "block" | "block-beta" => first_word == "block" || first_word.starts_with("block:"),
        _ => false,
    };
    if keyword_opener {
        return true;
    }
    // Block braces like `state Running {`, `class Foo {`, or `ENTITY {` end the
    // line with `{`, unlike ER relations (`A ||--o{ B : has`) or node labels.
    trimmed.ends_with('{')
}

#[cfg(test)]
mod tests;
