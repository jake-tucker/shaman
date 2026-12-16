//! Shared types and compact transcript formatting for Broker `preview_visual`
//! diagnostics.
//!
//! `preview_visual` runs isolated inline HTML on the owning Server and returns
//! compact structured diagnostics beside an actual PNG content block. Keeping
//! these types and their formatting helpers here lets the Server and every
//! Client (desktop, TUI, and thin client) present a compact preview row with
//! expandable diagnostics while keeping raw HTML and unpublished image bytes
//! out of ordinary tool details.

use std::fmt::{self, Write as _};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The Broker Tool through which an Agent previews an isolated inline HTML
/// visual before publication.
pub const PREVIEW_VISUAL_TOOL: &str = "preview_visual";

/// Opaque, session-scoped identifier returned by a successful `preview_visual`
/// call.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(transparent)]
pub struct PreviewId(String);

impl PreviewId {
    /// Generates a fresh opaque preview identifier.
    pub fn fresh() -> Self {
        Self(format!("pv_{}", Uuid::new_v4().simple()))
    }

    /// Parses an identifier string (must be non-empty and ASCII-safe).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > 80
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return None;
        }
        Some(Self(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PreviewId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One bounded console output entry captured during a visual preview.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewConsoleEntry {
    pub level: String,
    pub text: String,
}

/// One bounded uncaught script exception captured during a visual preview.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewScriptException {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

/// One bounded missing or blocked resource captured during a visual preview.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewResourceIssue {
    pub url: String,
    pub resource_type: String,
    pub reason: String,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Structured diagnostics returned by a successful `preview_visual` call.
///
/// Raw HTML and PNG image bytes are deliberately absent from this structure:
/// the PNG is returned as an MCP image content block to the calling Agent, and
/// both raw payloads stay out of normal tool details.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewVisualDiagnostics {
    pub preview_id: PreviewId,
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    pub horizontal_overflow: bool,
    #[serde(default)]
    pub console: Vec<PreviewConsoleEntry>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub console_truncated: bool,
    #[serde(default)]
    pub exceptions: Vec<PreviewScriptException>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exceptions_truncated: bool,
    #[serde(default)]
    pub blocked_resources: Vec<PreviewResourceIssue>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub blocked_resources_truncated: bool,
    #[serde(default)]
    pub missing_resources: Vec<PreviewResourceIssue>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub missing_resources_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl PreviewVisualDiagnostics {
    /// Parses `output` as a [`PreviewVisualDiagnostics`] JSON payload when
    /// present.
    pub fn parse(output: &str) -> Option<Self> {
        let trimmed = output.trim();
        if !trimmed.starts_with('{') {
            return None;
        }
        serde_json::from_str(trimmed).ok()
    }

    /// Concise one-line label for a collapsed preview activity row.
    pub fn compact_summary(&self) -> String {
        let mut parts = vec![format!(
            "{}×{} px",
            self.viewport_width, self.captured_height
        )];
        if self.truncated {
            parts.push(format!("truncated from {} px", self.content_height));
        }
        if self.horizontal_overflow {
            parts.push(format!("horizontal overflow ({} px)", self.content_width));
        }
        if !self.exceptions.is_empty() {
            parts.push(counted(self.exceptions.len(), "exception", "exceptions"));
        }
        if !self.blocked_resources.is_empty() {
            parts.push(format!("{} blocked", self.blocked_resources.len()));
        }
        if !self.missing_resources.is_empty() {
            parts.push(format!("{} missing", self.missing_resources.len()));
        }
        format!("Preview visual · {}", parts.join(" · "))
    }

    /// Readable multi-line diagnostics for an expanded preview activity row.
    pub fn expandable_diagnostics(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "Viewport: {} px wide · content {}×{} px · captured {} px high",
            self.viewport_width, self.content_width, self.content_height, self.captured_height
        );
        let _ = writeln!(out, "Preview ID: {}", self.preview_id);

        if self.truncated || self.horizontal_overflow {
            let mut flags = Vec::new();
            if self.truncated {
                flags.push(format!(
                    "truncated at {} px (full content height {} px)",
                    self.captured_height, self.content_height
                ));
            }
            if self.horizontal_overflow {
                flags.push(format!(
                    "horizontal overflow ({} px > {} px viewport)",
                    self.content_width, self.viewport_width
                ));
            }
            let _ = writeln!(out, "Layout flags: {}", flags.join("; "));
        }

        if !self.warnings.is_empty() {
            let _ = writeln!(out, "Warnings:");
            for warning in &self.warnings {
                let _ = writeln!(out, "  - {warning}");
            }
        }

        if !self.exceptions.is_empty() {
            let suffix = if self.exceptions_truncated {
                ", truncated"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "Script exceptions ({}{suffix}):",
                self.exceptions.len()
            );
            for exc in &self.exceptions {
                match (exc.line, exc.column) {
                    (Some(line), Some(col)) => {
                        let _ = writeln!(out, "  - {} (line {line}:{col})", exc.message);
                    }
                    (Some(line), None) => {
                        let _ = writeln!(out, "  - {} (line {line})", exc.message);
                    }
                    _ => {
                        let _ = writeln!(out, "  - {}", exc.message);
                    }
                }
            }
        }

        if !self.blocked_resources.is_empty() {
            let suffix = if self.blocked_resources_truncated {
                ", truncated"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "Blocked resources ({}{suffix}):",
                self.blocked_resources.len()
            );
            for issue in &self.blocked_resources {
                let _ = writeln!(
                    out,
                    "  - [{}] {} ({})",
                    issue.resource_type, issue.url, issue.reason
                );
            }
        }

        if !self.missing_resources.is_empty() {
            let suffix = if self.missing_resources_truncated {
                ", truncated"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "Missing resources ({}{suffix}):",
                self.missing_resources.len()
            );
            for issue in &self.missing_resources {
                let _ = writeln!(
                    out,
                    "  - [{}] {} ({})",
                    issue.resource_type, issue.url, issue.reason
                );
            }
        }

        if !self.console.is_empty() {
            let suffix = if self.console_truncated {
                ", truncated"
            } else {
                ""
            };
            let _ = writeln!(out, "Console ({}{suffix}):", self.console.len());
            for entry in &self.console {
                let _ = writeln!(out, "  - [{}] {}", entry.level, entry.text);
            }
        }

        if self.warnings.is_empty()
            && self.exceptions.is_empty()
            && self.blocked_resources.is_empty()
            && self.missing_resources.is_empty()
            && self.console.is_empty()
        {
            let _ = writeln!(out, "Diagnostics: clean (no errors or blocked resources)");
        }

        out.trim_end().to_owned()
    }
}

/// Compact one-line summary for a `shaman/preview_visual` Tool Call row across
/// all states (active, completed, failed, interrupted).
pub fn format_preview_visual_label(input: &str, output: &str) -> String {
    if let Some(diagnostics) = PreviewVisualDiagnostics::parse(output) {
        return diagnostics.compact_summary();
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        "Preview visual".to_owned()
    } else {
        format!("Preview visual · {trimmed}")
    }
}

/// Expandable diagnostics text for a `shaman/preview_visual` Tool Call row,
/// returning `Some(formatted)` when `output` is structured preview diagnostics
/// JSON, or `None` so callers fall back to plain `output` (for example, an
/// error refusal message).
pub fn format_preview_visual_diagnostics(output: &str) -> Option<String> {
    PreviewVisualDiagnostics::parse(output).map(|diag| diag.expandable_diagnostics())
}

fn counted(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_diagnostics() -> PreviewVisualDiagnostics {
        PreviewVisualDiagnostics {
            preview_id: PreviewId::parse("pv_0123456789abcdef0123456789abcdef").unwrap(),
            viewport_width: 760,
            content_width: 920,
            content_height: 5100,
            captured_height: 4000,
            truncated: true,
            horizontal_overflow: true,
            console: vec![PreviewConsoleEntry {
                level: "warn".to_owned(),
                text: "wide chart".to_owned(),
            }],
            console_truncated: false,
            exceptions: vec![PreviewScriptException {
                message: "ReferenceError: foo is not defined".to_owned(),
                line: Some(12),
                column: Some(5),
            }],
            exceptions_truncated: false,
            blocked_resources: vec![PreviewResourceIssue {
                url: "https://cdn.example.com/chart.js".to_owned(),
                resource_type: "script".to_owned(),
                reason: "blocked by preview isolation".to_owned(),
            }],
            blocked_resources_truncated: false,
            missing_resources: vec![],
            missing_resources_truncated: false,
            warnings: vec![
                "Screenshot was truncated at 4,000 px height (content height is 5,100 px)."
                    .to_owned(),
            ],
        }
    }

    #[test]
    fn compact_summary_and_expandable_diagnostics_surface_all_flags_without_payloads() {
        let diag = sample_diagnostics();
        let json = serde_json::to_string(&diag).expect("serialize diagnostics");

        let label = format_preview_visual_label("html=inline HTML (1.2 KiB)", &json);
        assert_eq!(
            label,
            "Preview visual · 760×4000 px · truncated from 5100 px · horizontal overflow (920 px) · 1 exception · 1 blocked"
        );

        let expanded = format_preview_visual_diagnostics(&json).expect("formats diagnostics");
        assert!(
            expanded
                .contains("Viewport: 760 px wide · content 920×5100 px · captured 4000 px high")
        );
        assert!(expanded.contains("Preview ID: pv_0123456789abcdef0123456789abcdef"));
        assert!(expanded.contains("truncated at 4000 px"));
        assert!(expanded.contains("horizontal overflow (920 px > 760 px viewport)"));
        assert!(expanded.contains("ReferenceError: foo is not defined (line 12:5)"));
        assert!(expanded.contains("https://cdn.example.com/chart.js"));
        assert!(expanded.contains("[warn] wide chart"));
    }

    #[test]
    fn active_or_failed_preview_uses_compact_input_or_plain_label() {
        assert_eq!(format_preview_visual_label("", ""), "Preview visual");
        assert_eq!(
            format_preview_visual_label("html=inline HTML (2.0 KiB) viewport_width=640", ""),
            "Preview visual · html=inline HTML (2.0 KiB) viewport_width=640"
        );
        assert_eq!(
            format_preview_visual_diagnostics("Preview browser is not installed."),
            None
        );
    }
}
