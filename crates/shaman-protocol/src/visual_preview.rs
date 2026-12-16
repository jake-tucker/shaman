//! Shared types and compact transcript formatting for Broker `preview_visual`
//! diagnostics.
//!
//! `preview_visual` runs isolated inline HTML on the owning Server and returns
//! compact structured diagnostics beside an actual PNG content block. Keeping
//! these types and their formatting helpers here lets the Server and every
//! Client (desktop, TUI, and thin client) present a compact preview row with
//! expandable diagnostics while keeping raw HTML and unpublished image bytes
//! out of ordinary tool details.

use std::{
    borrow::Cow,
    fmt::{self, Write as _},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{SessionId, SessionTimestamp};

/// The Broker Tool through which an Agent previews an isolated inline HTML
/// visual before publication.
pub const PREVIEW_VISUAL_TOOL: &str = "preview_visual";

/// The Broker Tool through which an Agent commits a checked preview as an
/// immutable session-owned visual and receives a `shaman-visual` reference.
pub const PUBLISH_VISUAL_TOOL: &str = "publish_visual";

/// URI scheme used for labelled Markdown references to published visuals
/// (`[Title](shaman-visual://<visual_id>)`).
pub const SHAMAN_VISUAL_SCHEME: &str = "shaman-visual";

/// Maximum total size in bytes of a complete published visual excluding
/// bundled libraries (25 MiB, per spec #1211).
pub const MAX_PUBLISHED_VISUAL_BYTES: usize = 25 * 1024 * 1024;

/// Maximum length in Unicode scalar values of a published visual's title.
pub const MAX_VISUAL_TITLE_CHARS: usize = 160;

/// Minimum length in Unicode scalar values of a meaningful published visual
/// description (text alternative).
pub const MIN_VISUAL_DESCRIPTION_CHARS: usize = 12;

/// Maximum length in Unicode scalar values of a published visual's description.
pub const MAX_VISUAL_DESCRIPTION_CHARS: usize = 2_000;

/// Session API route returning lightweight metadata for one published visual
/// owned by `{session_id}` (never raw HTML or still PNG bytes).
pub const SESSION_VISUAL_PATH: &str = "/v1/sessions/{session_id}/visuals/{visual_id}";

/// Session API route returning the captured still preview bytes for one
/// published visual owned by `{session_id}`.
pub const SESSION_VISUAL_STILL_PATH: &str = "/v1/sessions/{session_id}/visuals/{visual_id}/still";

/// Session API route returning the immutable authored HTML document bytes for
/// one published visual owned by `{session_id}`.
pub const SESSION_VISUAL_DOCUMENT_PATH: &str =
    "/v1/sessions/{session_id}/visuals/{visual_id}/document";

/// Session API route returning one captured asset bound by `{visual_id}` in
/// `{session_id}` (never served by content hash alone).
pub const SESSION_VISUAL_ASSET_PATH: &str =
    "/v1/sessions/{session_id}/visuals/{visual_id}/assets/{content_hash}";

/// Content types a published visual's HTML document route may return.
pub const VISUAL_DOCUMENT_CONTENT_TYPES: [&str; 1] = ["text/html; charset=utf-8"];

/// Content types a published visual's captured asset route may return.
pub const VISUAL_ASSET_CONTENT_TYPES: [&str; 11] = [
    "application/javascript",
    "text/css",
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/svg+xml",
    "font/woff2",
    "font/woff",
    "font/ttf",
    "application/octet-stream",
];

/// Builds [`SESSION_VISUAL_PATH`] for one published visual of one Session.
pub fn session_visual_path(session_id: SessionId, visual_id: &VisualId) -> String {
    SESSION_VISUAL_PATH
        .replace("{session_id}", &session_id.to_string())
        .replace("{visual_id}", visual_id.as_str())
}

/// Builds [`SESSION_VISUAL_STILL_PATH`] for one published visual of one Session.
pub fn session_visual_still_path(session_id: SessionId, visual_id: &VisualId) -> String {
    SESSION_VISUAL_STILL_PATH
        .replace("{session_id}", &session_id.to_string())
        .replace("{visual_id}", visual_id.as_str())
}

/// Builds [`SESSION_VISUAL_DOCUMENT_PATH`] for one published visual of one Session.
pub fn session_visual_document_path(session_id: SessionId, visual_id: &VisualId) -> String {
    SESSION_VISUAL_DOCUMENT_PATH
        .replace("{session_id}", &session_id.to_string())
        .replace("{visual_id}", visual_id.as_str())
}

/// Builds [`SESSION_VISUAL_ASSET_PATH`] for one bound asset of one published visual.
pub fn session_visual_asset_path(
    session_id: SessionId,
    visual_id: &VisualId,
    content_hash: &str,
) -> String {
    SESSION_VISUAL_ASSET_PATH
        .replace("{session_id}", &session_id.to_string())
        .replace("{visual_id}", visual_id.as_str())
        .replace("{content_hash}", content_hash)
}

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
///
/// While active and preparing the managed preview browser, `progress` carries
/// the live installation milestone (download bytes/percent, verification,
/// extraction) so readers see actual progress on the preview row. Once
/// completed diagnostics arrive in `output`, the structured summary takes over.
pub fn format_preview_visual_label(input: &str, output: &str, progress: Option<&str>) -> String {
    if let Some(diagnostics) = PreviewVisualDiagnostics::parse(output) {
        return diagnostics.compact_summary();
    }
    if let Some(progress) = progress.map(str::trim).filter(|p| !p.is_empty()) {
        return format!("Preview visual · {}", lowercase_leading(progress));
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

/// Opaque, immutable identifier returned by a successful `publish_visual` call.
///
/// Revisions always receive a fresh `VisualId` so earlier published visuals
/// remain intact.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct VisualId(String);

impl VisualId {
    /// Generates a fresh opaque published visual identifier.
    pub fn fresh() -> Self {
        Self(format!("vis_{}", Uuid::new_v4().simple()))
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

    /// Parses a `shaman-visual://<visual_id>` (or `shaman-visual:<visual_id>`)
    /// URI into a [`VisualId`].
    pub fn parse_uri(uri: &str) -> Option<Self> {
        let trimmed = uri.trim();
        let rest = trimmed
            .strip_prefix("shaman-visual://")
            .or_else(|| trimmed.strip_prefix("shaman-visual:"))?;
        if rest.contains('/') || rest.contains('?') || rest.contains('#') {
            return None;
        }
        Self::parse(rest)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Canonical URI using the `shaman-visual` scheme.
    pub fn uri(&self) -> String {
        format!("{SHAMAN_VISUAL_SCHEME}://{}", self.0)
    }

    /// Labelled CommonMark link referencing this visual using the
    /// `shaman-visual` scheme (`[Title](shaman-visual://<visual_id>)`).
    pub fn markdown_reference(&self, title: &str) -> String {
        let escaped = escape_markdown_link_label(title);
        let label = if escaped.is_empty() {
            self.0.as_str()
        } else {
            escaped.as_str()
        };
        format!("[{label}]({})", self.uri())
    }
}

impl fmt::Display for VisualId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Escapes `\` and square brackets and collapses whitespace so `label` forms a
/// valid CommonMark link label inside `[...]`.
fn escape_markdown_link_label(label: &str) -> String {
    let collapsed = label.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::with_capacity(collapsed.len());
    for ch in collapsed.chars() {
        if matches!(ch, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Measured layout geometry preserved with a published visual so clients can
/// reserve space before loading its still or live view.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VisualMeasurements {
    pub viewport_width: u32,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub horizontal_overflow: bool,
}

/// One captured asset bound to a published visual by content hash.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct VisualAssetBinding {
    pub key: String,
    pub content_hash: String,
    pub mime_type: String,
    pub byte_length: u64,
}

/// Lightweight metadata for a published visual returned by
/// `GET /v1/sessions/{session_id}/visuals/{visual_id}`.
///
/// Raw HTML and PNG bytes are deliberately omitted so callers fetch them on
/// demand through dedicated bounded routes.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PublishedVisualSummary {
    pub visual_id: VisualId,
    pub title: String,
    pub description: String,
    pub measurements: VisualMeasurements,
    pub document_bytes: u64,
    pub still_bytes: u64,
    pub still_mime_type: String,
    pub still_width: u32,
    pub still_height: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<VisualAssetBinding>,
    pub created_at: SessionTimestamp,
}

/// Compact structured result returned by a successful `publish_visual` Broker
/// Tool call.
///
/// Contains only bounded metadata and the labelled `shaman-visual` Markdown
/// reference — never raw HTML or still PNG bytes.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PublishVisualResult {
    pub visual_id: VisualId,
    pub title: String,
    pub description: String,
    pub markdown_reference: String,
    pub measurements: VisualMeasurements,
    pub document_bytes: u64,
    pub still_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<VisualAssetBinding>,
}

impl PublishVisualResult {
    /// Parses `output` as a [`PublishVisualResult`] JSON payload when present.
    pub fn parse(output: &str) -> Option<Self> {
        let trimmed = output.trim();
        if !trimmed.starts_with('{') {
            return None;
        }
        serde_json::from_str(trimmed).ok()
    }

    /// Concise one-line label for a collapsed publication activity row.
    pub fn compact_summary(&self) -> String {
        let title = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            format!(
                "Publish visual · {}×{} px",
                self.measurements.viewport_width, self.measurements.captured_height
            )
        } else {
            format!("Publish visual · {title}")
        }
    }

    /// Readable multi-line details for an expanded publication activity row.
    pub fn expandable_details(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Title: {}", self.title);
        let _ = writeln!(out, "Description: {}", self.description);
        let _ = writeln!(out, "Visual ID: {}", self.visual_id);
        let _ = writeln!(out, "Reference: {}", self.markdown_reference);
        let _ = writeln!(
            out,
            "Dimensions: {} px wide · content {}×{} px · still {} px high",
            self.measurements.viewport_width,
            self.measurements.content_width,
            self.measurements.content_height,
            self.measurements.captured_height
        );
        let _ = writeln!(
            out,
            "Size: document {} · still {}",
            compact_bytes(self.document_bytes),
            compact_bytes(self.still_bytes)
        );
        if !self.assets.is_empty() {
            let _ = writeln!(
                out,
                "Captured assets: {}",
                counted(self.assets.len(), "asset", "assets")
            );
        }
        if self.measurements.truncated || self.measurements.horizontal_overflow {
            let mut flags = Vec::new();
            if self.measurements.truncated {
                flags.push(format!(
                    "still truncated at {} px (full content height {} px)",
                    self.measurements.captured_height, self.measurements.content_height
                ));
            }
            if self.measurements.horizontal_overflow {
                flags.push(format!(
                    "horizontal overflow ({} px > {} px viewport)",
                    self.measurements.content_width, self.measurements.viewport_width
                ));
            }
            let _ = writeln!(out, "Layout flags: {}", flags.join("; "));
        }
        out.trim_end().to_owned()
    }
}

/// Compact one-line summary for a `shaman/publish_visual` Tool Call row across
/// all states (active, completed, failed, interrupted).
pub fn format_publish_visual_label(input: &str, output: &str) -> String {
    if let Some(published) = PublishVisualResult::parse(output) {
        return published.compact_summary();
    }
    if let Some(title) = extract_compact_input_title(input) {
        return format!("Publish visual · {title}");
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        "Publish visual".to_owned()
    } else {
        format!("Publish visual · {trimmed}")
    }
}

/// Expandable details text for a `shaman/publish_visual` Tool Call row,
/// returning `Some(formatted)` when `output` is structured publication JSON,
/// or `None` so callers fall back to plain `output` (such as a refusal reason).
pub fn format_publish_visual_details(output: &str) -> Option<String> {
    PublishVisualResult::parse(output).map(|published| published.expandable_details())
}

fn extract_compact_input_title(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.starts_with('{')
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(title) = value.get("title").and_then(serde_json::Value::as_str)
    {
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if !title.is_empty() {
            return Some(title);
        }
    }
    None
}

fn compact_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn lowercase_leading(text: &str) -> Cow<'_, str> {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return Cow::Borrowed(text);
    };
    if !first.is_uppercase() {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    for ch in first.to_lowercase() {
        out.push(ch);
    }
    out.push_str(chars.as_str());
    Cow::Owned(out)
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

        let label = format_preview_visual_label("html=inline HTML (1.2 KiB)", &json, None);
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
        assert_eq!(format_preview_visual_label("", "", None), "Preview visual");
        assert_eq!(
            format_preview_visual_label("html=inline HTML (2.0 KiB) viewport_width=640", "", None),
            "Preview visual · html=inline HTML (2.0 KiB) viewport_width=640"
        );
        assert_eq!(
            format_preview_visual_label(
                "html=inline HTML (2.0 KiB)",
                "",
                Some("Downloading preview browser · 24.5 / 100.0 MiB (25%)"),
            ),
            "Preview visual · downloading preview browser · 24.5 / 100.0 MiB (25%)"
        );
        assert_eq!(
            format_preview_visual_label(
                "html=inline HTML (2.0 KiB)",
                "",
                Some("preparing preview browser"),
            ),
            "Preview visual · preparing preview browser"
        );
        assert_eq!(
            format_preview_visual_diagnostics("Preview browser is not installed."),
            None
        );
    }

    #[test]
    fn visual_id_uri_and_markdown_reference_round_trip_and_escape_brackets() {
        let id = VisualId::parse("vis_0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(
            id.uri(),
            "shaman-visual://vis_0123456789abcdef0123456789abcdef"
        );
        assert_eq!(VisualId::parse_uri(&id.uri()), Some(id.clone()));
        assert_eq!(
            VisualId::parse_uri("shaman-visual:vis_0123456789abcdef0123456789abcdef"),
            Some(id.clone())
        );
        assert_eq!(VisualId::parse_uri("https://example.com/vis_123"), None);
        assert_eq!(VisualId::parse_uri("shaman-visual://vis_123/extra"), None);
        assert_eq!(
            id.markdown_reference("Latency [p95]\ncomparison"),
            "[Latency \\[p95\\] comparison](shaman-visual://vis_0123456789abcdef0123456789abcdef)"
        );
    }

    #[test]
    fn publish_visual_compact_summary_and_details_keep_payloads_out() {
        let id = VisualId::parse("vis_abcdef0123456789abcdef0123456789").unwrap();
        let result = PublishVisualResult {
            visual_id: id.clone(),
            title: "Benchmark latency".to_owned(),
            description: "Bar chart comparing p50 and p95 latency across builds A and B."
                .to_owned(),
            markdown_reference: id.markdown_reference("Benchmark latency"),
            measurements: VisualMeasurements {
                viewport_width: 760,
                content_width: 760,
                content_height: 420,
                captured_height: 420,
                truncated: false,
                horizontal_overflow: false,
            },
            document_bytes: 2048,
            still_bytes: 18432,
            assets: vec![],
        };
        let json = serde_json::to_string(&result).expect("serialize publish result");
        assert_eq!(
            format_publish_visual_label("", &json),
            "Publish visual · Benchmark latency"
        );
        let details = format_publish_visual_details(&json).expect("formats details");
        assert!(details.contains("Title: Benchmark latency"));
        assert!(details.contains("Description: Bar chart comparing p50 and p95 latency"));
        assert!(details.contains("Visual ID: vis_abcdef0123456789abcdef0123456789"));
        assert!(details.contains(
            "Reference: [Benchmark latency](shaman-visual://vis_abcdef0123456789abcdef0123456789)"
        ));
        assert!(
            details.contains("Dimensions: 760 px wide · content 760×420 px · still 420 px high")
        );
        assert!(details.contains("Size: document 2.0 KiB · still 18.0 KiB"));
    }
}
