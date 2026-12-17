//! Shared Mermaid metadata extraction, fence info recognition, and syntax
//! tokenization used by both the desktop app and the TUI.

pub mod corpus;

use std::ops::Range;

/// Whether a fenced code block's info string names Mermaid (case-insensitive
/// first whitespace-separated token).
pub fn is_mermaid_info(info: &str) -> bool {
    info.split_whitespace()
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case("mermaid"))
}

/// Extracted human-readable diagram type and optional title for accessible
/// naming and diagram headers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagramMeta {
    pub kind: &'static str,
    pub title: Option<String>,
}

impl DiagramMeta {
    /// Accessible name combining diagram type and title (e.g.
    /// `"Flowchart: Request flow"`), or type alone when untitled
    /// (`"Flowchart"`).
    pub fn accessible_name(&self) -> String {
        match &self.title {
            Some(title) if !title.is_empty() => format!("{}: {title}", self.kind),
            _ => self.kind.to_owned(),
        }
    }
}

/// Semantic token kinds emitted by [`tokenize`] for theme-aware Mermaid syntax
/// highlighting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TokenKind {
    Comment,
    String,
    Operator,
    Number,
    Type,
    Keyword,
    Punctuation,
}

/// One highlighted byte range within a Mermaid source string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Token {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

/// Extracts diagram type and title from Mermaid source, handling YAML front
/// matter, comments/directives, body `title` lines, inline `pie title`,
/// `accTitle`, and C4 `Title(...)`.
pub fn metadata(source: &str) -> DiagramMeta {
    let cleaned_lines = cleaned_non_comment_lines(source);
    let mut fm_title = None;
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
    let kind = known_diagram_kind(header_word).unwrap_or("Mermaid diagram");

    let mut body_title = None;
    let mut acc_title = None;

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

/// First non-comment, non-frontmatter header token of a Mermaid block,
/// sanitized for display in unsupported-diagram fallback reasons.
pub fn first_header_token(source: &str) -> Option<String> {
    let (header_line, _) = header_and_body_lines(source)?;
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

/// Splits Mermaid source into its first non-comment, non-directive,
/// non-frontmatter header line and all remaining cleaned body lines.
pub fn header_and_body_lines(source: &str) -> Option<(&str, Vec<&str>)> {
    let cleaned = cleaned_non_comment_lines(source);
    let idx = skip_frontmatter(&cleaned);
    let header_line = cleaned.get(idx).copied()?;
    Some((header_line, cleaned[idx + 1..].to_vec()))
}

/// Linear-time Mermaid syntax tokenizer, capped to `max_bytes` (clamped down to
/// a UTF-8 char boundary). Returned ranges are sorted and non-overlapping.
pub fn tokenize(code: &str, max_bytes: usize) -> Vec<Token> {
    let src = if code.len() > max_bytes {
        let mut end = max_bytes;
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
            out.push(Token {
                range: start..i,
                kind: TokenKind::Comment,
            });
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
            out.push(Token {
                range: start..i,
                kind: TokenKind::String,
            });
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
            out.push(Token {
                range: start..i,
                kind: TokenKind::String,
            });
            continue;
        }
        // Front matter fence `---` on its own line
        if (i == 0 || bytes[i - 1] == b'\n')
            && src[i..].starts_with("---")
            && matches!(bytes.get(i + 3), None | Some(b'\n' | b'\r'))
        {
            out.push(Token {
                range: i..i + 3,
                kind: TokenKind::Punctuation,
            });
            i += 3;
            continue;
        }
        // Mermaid arrows and connectors (`-->`, `-.->`, `==>`, `->>`, `-->>`, `:::`, `<|--`, etc.)
        if let Some(len) = arrow_len(&src[i..]) {
            out.push(Token {
                range: i..i + len,
                kind: TokenKind::Operator,
            });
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
            out.push(Token {
                range: start..i,
                kind: TokenKind::Number,
            });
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
            if known_diagram_kind(word).is_some() {
                out.push(Token {
                    range: start..i,
                    kind: TokenKind::Type,
                });
            } else if is_mermaid_keyword(word) {
                out.push(Token {
                    range: start..i,
                    kind: TokenKind::Keyword,
                });
            }
            continue;
        }
        // Punctuation brackets/delimiters
        if matches!(
            b,
            b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'|' | b':' | b';'
        ) {
            out.push(Token {
                range: i..i + 1,
                kind: TokenKind::Punctuation,
            });
            i += 1;
            continue;
        }
        let ch = src[i..].chars().next().map_or(1, char::len_utf8);
        i += ch;
    }
    out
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

/// Maps a recognized Mermaid header keyword to its reader-facing English name.
pub fn known_diagram_kind(header: &str) -> Option<&'static str> {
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

const MAX_FILENAME_STEM: usize = 64;

const RESERVED_STEMS: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Derives a clean, cross-platform export filename for a Mermaid diagram from
/// its optional title, human-readable kind, and file extension (without dot).
///
/// Mirrors desktop export naming: prefers the title over the kind, lowercases
/// ASCII alphanumerics, collapses non-alphanumerics to `-`, caps the stem at 64
/// characters, and falls back to `"diagram"` for empty or Windows-reserved
/// stems.
pub fn suggested_filename(title: Option<&str>, kind: &str, extension: &str) -> String {
    let raw = title
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| kind.trim());
    let mut slug = String::with_capacity(raw.len().min(MAX_FILENAME_STEM));
    let mut last_dash = true;
    for ch in raw.chars() {
        if slug.len() >= MAX_FILENAME_STEM {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    let stem = if slug.is_empty() || RESERVED_STEMS.contains(&slug.as_str()) {
        "diagram"
    } else {
        slug.as_str()
    };
    let ext = extension.trim_start_matches('.');
    format!("{stem}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::suggested_filename;

    #[test]
    fn suggested_filename_prefers_title_and_slugifies() {
        assert_eq!(
            suggested_filename(Some("Request / Auth Flow!"), "Flowchart", "svg"),
            "request-auth-flow.svg"
        );
        assert_eq!(
            suggested_filename(Some("  "), "Sequence diagram", "png"),
            "sequence-diagram.png"
        );
        assert_eq!(
            suggested_filename(None, "Flowchart", "png"),
            "flowchart.png"
        );
    }

    #[test]
    fn suggested_filename_falls_back_on_empty_unicode_or_reserved() {
        assert_eq!(
            suggested_filename(Some("!!!"), "Flowchart", "svg"),
            "diagram.svg"
        );
        assert_eq!(
            suggested_filename(Some("CON"), "Flowchart", "png"),
            "diagram.png"
        );
        assert_eq!(
            suggested_filename(Some("nul"), "Flowchart", "svg"),
            "diagram.svg"
        );
    }

    #[test]
    fn suggested_filename_caps_stem_length_without_trailing_dash() {
        let long = "a".repeat(63) + " bbbbb";
        let name = suggested_filename(Some(&long), "Flowchart", "svg");
        let stem = name.strip_suffix(".svg").unwrap();
        assert!(stem.len() <= 64);
        assert!(!stem.ends_with('-'));
        assert_eq!(stem, "a".repeat(63));
    }
}
