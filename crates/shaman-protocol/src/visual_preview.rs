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

/// The Broker Tool through which an Agent reads Shaman's concise visual
/// authoring guide by topic (index + Mermaid subset, extensible for interactive
/// HTML visual topics).
pub const READ_VISUAL_GUIDE_TOOL: &str = "read_visual_guide";

/// The Broker Tool through which an Agent previews an isolated inline HTML
/// visual before publication.
pub const PREVIEW_VISUAL_TOOL: &str = "preview_visual";

/// The Broker Tool through which an Agent commits a checked preview as an
/// immutable session-owned visual and receives a `shaman-visual` reference.
pub const PUBLISH_VISUAL_TOOL: &str = "publish_visual";

/// The Broker Tool through which an Agent prepares a standalone offline HTML
/// export of a published session-owned visual in Shaman-managed storage.
pub const EXPORT_VISUAL_TOOL: &str = "export_visual";

/// URI scheme used for labelled Markdown references to published visuals
/// (`[Title](shaman-visual://<visual_id>)`).
pub const SHAMAN_VISUAL_SCHEME: &str = "shaman-visual";

/// Maximum total size in bytes of a complete published visual excluding
/// bundled libraries (25 MiB, per spec #1211).
pub const MAX_PUBLISHED_VISUAL_BYTES: usize = 25 * 1024 * 1024;

/// Maximum size in bytes of a standalone offline HTML visual export (64 MiB),
/// bounding the single self-contained file after inlining embedded images,
/// bundled libraries, fonts, licence notices, and `srcdoc` encoding.
pub const MAX_EXPORTED_VISUAL_HTML_BYTES: usize = 64 * 1024 * 1024;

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

/// Session API route returning a single self-contained standalone offline HTML
/// file for one published visual owned by `{session_id}`.
pub const SESSION_VISUAL_EXPORT_PATH: &str = "/v1/sessions/{session_id}/visuals/{visual_id}/export";

/// Content types a published visual's HTML document route may return.
pub const VISUAL_DOCUMENT_CONTENT_TYPES: [&str; 1] = ["text/html; charset=utf-8"];

/// Content types a published visual's captured asset route may return.
pub const VISUAL_ASSET_CONTENT_TYPES: [&str; 12] = [
    "application/javascript",
    "text/css",
    "text/plain; charset=utf-8",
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

/// Builds [`SESSION_VISUAL_EXPORT_PATH`] for one published visual of one Session.
pub fn session_visual_export_path(session_id: SessionId, visual_id: &VisualId) -> String {
    SESSION_VISUAL_EXPORT_PATH
        .replace("{session_id}", &session_id.to_string())
        .replace("{visual_id}", visual_id.as_str())
}

/// Maximum stem length for derived standalone visual export filenames.
const MAX_VISUAL_EXPORT_STEM_LEN: usize = 64;

/// Derives a cross-platform safe `.html` filename from a visual's title.
///
/// Strips directory separators, traversal segments, control characters, and
/// Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`,
/// `LPT1`–`LPT9`), collapsing non-alphanumeric runs to `-` and falling back to
/// `"visual.html"`.
pub fn suggested_visual_export_filename(title: &str) -> String {
    let mut stem = String::with_capacity(title.len().min(MAX_VISUAL_EXPORT_STEM_LEN));
    let mut prev_sep = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            if stem.len() >= MAX_VISUAL_EXPORT_STEM_LEN {
                break;
            }
            stem.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && stem.len() < MAX_VISUAL_EXPORT_STEM_LEN {
            stem.push('-');
            prev_sep = true;
        }
    }
    while stem.ends_with('-') {
        stem.pop();
    }
    if stem.is_empty() || is_windows_reserved_stem(&stem) {
        "visual.html".to_owned()
    } else {
        format!("{stem}.html")
    }
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    matches!(
        stem,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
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

const fn default_true() -> bool {
    true
}

/// Colour-scheme appearance override emulated during a visual preview.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewAppearance {
    #[default]
    Light,
    Dark,
}

impl PreviewAppearance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("light") {
            Some(Self::Light)
        } else if trimmed.eq_ignore_ascii_case("dark") {
            Some(Self::Dark)
        } else {
            None
        }
    }
}

impl fmt::Display for PreviewAppearance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a preview viewport reached its capture point.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewReadinessKind {
    /// Settled automatically once load, fonts, images, and layout stabilized.
    #[default]
    Automatic,
    /// Page explicitly signalled readiness via `shaman.ready()`.
    ExplicitReady,
    /// Continuously animated page captured after its bounded animation settle window.
    ContinuousAnimation,
    /// Readiness deadline elapsed before `shaman.ready()` or full settle completed;
    /// captured the current frame explicitly.
    Deadline,
}

impl PreviewReadinessKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::ExplicitReady => "shaman.ready()",
            Self::ContinuousAnimation => "continuous animation",
            Self::Deadline => "readiness deadline",
        }
    }
}

/// Readiness timing and animation-handling summary for one previewed viewport.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewReadiness {
    #[serde(default)]
    pub kind: PreviewReadinessKind,
    #[serde(default)]
    pub elapsed_ms: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub chart_animation_suppressed: bool,
}

/// Measured layout geometry, readiness, and bounded diagnostics for one
/// viewport checked inside a `preview_visual` call.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewViewportDiagnostics {
    pub label: String,
    pub viewport_width: u32,
    #[serde(default)]
    pub appearance: PreviewAppearance,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    pub horizontal_overflow: bool,
    #[serde(default)]
    pub readiness: PreviewReadiness,
    #[serde(default = "default_true")]
    pub screenshot_included: bool,
    #[serde(default)]
    pub screenshot_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_omitted_reason: Option<String>,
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

/// Structured diagnostics returned by a successful `preview_visual` call.
///
/// Raw HTML and PNG image bytes are deliberately absent from this structure:
/// the PNG screenshots are returned as labelled MCP image content blocks to the
/// calling Agent, and both raw payloads stay out of normal tool details.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PreviewVisualDiagnostics {
    pub preview_id: PreviewId,
    pub viewport_width: u32,
    #[serde(default)]
    pub appearance: PreviewAppearance,
    pub content_width: u32,
    pub content_height: u32,
    pub captured_height: u32,
    pub truncated: bool,
    pub horizontal_overflow: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<PreviewReadiness>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub viewports: Vec<PreviewViewportDiagnostics>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub payload_limited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshots_included: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshots_omitted: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_limit_bytes: Option<u64>,
}

impl PreviewVisualDiagnostics {
    /// Parses `output` as a [`PreviewVisualDiagnostics`] JSON payload when
    /// present, tolerating trailing non-JSON lines (such as concatenated MCP
    /// screenshot labels from providers that join all text content blocks).
    pub fn parse(output: &str) -> Option<Self> {
        let trimmed = output.trim();
        if !trimmed.starts_with('{') {
            return None;
        }
        serde_json::from_str(trimmed).ok().or_else(|| {
            let mut stream = serde_json::Deserializer::from_str(trimmed).into_iter::<Self>();
            stream.next().and_then(Result::ok)
        })
    }

    /// Concise one-line label for a collapsed preview activity row.
    pub fn compact_summary(&self) -> String {
        if self.viewports.len() > 1 {
            return self.compact_multi_viewport_summary();
        }
        let mut parts = vec![format!(
            "{}×{} px",
            self.viewport_width, self.captured_height
        )];
        if self.appearance == PreviewAppearance::Dark {
            parts.push("dark".to_owned());
        }
        if self.truncated {
            parts.push(format!("truncated from {} px", self.content_height));
        }
        if self.horizontal_overflow {
            parts.push(format!("horizontal overflow ({} px)", self.content_width));
        }
        if self.readiness.is_some_and(|r| r.timed_out) {
            parts.push("readiness timed out".to_owned());
        }
        if self.payload_limited {
            parts.push("screenshot omitted (payload limit)".to_owned());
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

    fn compact_multi_viewport_summary(&self) -> String {
        let viewport_tags: Vec<String> = self
            .viewports
            .iter()
            .map(|vp| format!("{}px {}", vp.viewport_width, vp.appearance))
            .collect();
        let mut parts = vec![format!(
            "{} ({})",
            counted(self.viewports.len(), "viewport", "viewports"),
            viewport_tags.join(", ")
        )];

        let truncated_count = self.viewports.iter().filter(|vp| vp.truncated).count();
        if truncated_count > 0 {
            parts.push(format!("{truncated_count} truncated"));
        }

        let overflowing: Vec<&str> = self
            .viewports
            .iter()
            .filter(|vp| vp.horizontal_overflow)
            .map(|vp| vp.label.as_str())
            .collect();
        if overflowing.len() == 1 {
            parts.push(format!("horizontal overflow ({})", overflowing[0]));
        } else if overflowing.len() > 1 {
            parts.push(format!("{} horizontal overflows", overflowing.len()));
        }

        let omitted_count = self.screenshots_omitted.unwrap_or_else(|| {
            self.viewports
                .iter()
                .filter(|vp| !vp.screenshot_included)
                .count()
        });
        if self.payload_limited || omitted_count > 0 {
            parts.push(format!(
                "{} omitted (payload limit)",
                counted(omitted_count.max(1), "screenshot", "screenshots")
            ));
        }

        if self.viewports.iter().any(|vp| vp.readiness.timed_out) {
            parts.push("readiness timed out".to_owned());
        }

        let exceptions: usize = self.viewports.iter().map(|vp| vp.exceptions.len()).sum();
        if exceptions > 0 {
            parts.push(counted(exceptions, "exception", "exceptions"));
        }
        let blocked: usize = self
            .viewports
            .iter()
            .map(|vp| vp.blocked_resources.len())
            .sum();
        if blocked > 0 {
            parts.push(format!("{blocked} blocked"));
        }
        let missing: usize = self
            .viewports
            .iter()
            .map(|vp| vp.missing_resources.len())
            .sum();
        if missing > 0 {
            parts.push(format!("{missing} missing"));
        }

        format!("Preview visual · {}", parts.join(" · "))
    }

    /// Readable multi-line diagnostics for an expanded preview activity row.
    pub fn expandable_diagnostics(&self) -> String {
        if self.viewports.len() > 1 {
            return self.expandable_multi_viewport_diagnostics();
        }
        let mut out = String::new();
        let appearance_suffix = if self.appearance == PreviewAppearance::Dark {
            " · dark"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "Viewport: {} px wide{appearance_suffix} · content {}×{} px · captured {} px high",
            self.viewport_width, self.content_width, self.content_height, self.captured_height
        );
        let _ = writeln!(out, "Preview ID: {}", self.preview_id);
        if let Some(readiness) = self.readiness {
            write_readiness_line(&mut out, "", readiness);
        }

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

        write_diagnostic_lists(
            &mut out,
            "",
            &self.warnings,
            &self.exceptions,
            self.exceptions_truncated,
            &self.blocked_resources,
            self.blocked_resources_truncated,
            &self.missing_resources,
            self.missing_resources_truncated,
            &self.console,
            self.console_truncated,
        );

        out.trim_end().to_owned()
    }

    fn expandable_multi_viewport_diagnostics(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Preview ID: {}", self.preview_id);
        let included = self.screenshots_included.unwrap_or_else(|| {
            self.viewports
                .iter()
                .filter(|vp| vp.screenshot_included)
                .count()
        });
        let omitted = self.screenshots_omitted.unwrap_or_else(|| {
            self.viewports
                .iter()
                .filter(|vp| !vp.screenshot_included)
                .count()
        });
        if self.payload_limited || omitted > 0 {
            let budget_note = match (self.payload_bytes, self.payload_limit_bytes) {
                (Some(used), Some(limit)) => {
                    format!(
                        " · payload {} / {} limit",
                        compact_bytes(used),
                        compact_bytes(limit)
                    )
                }
                _ => String::new(),
            };
            let _ = writeln!(
                out,
                "Viewports: {} checked · {included} screenshots included · {omitted} omitted due to provider payload limit{budget_note}",
                self.viewports.len()
            );
        } else {
            let _ = writeln!(
                out,
                "Viewports: {} checked ({included} screenshots included)",
                self.viewports.len()
            );
        }

        if !self.warnings.is_empty() {
            let _ = writeln!(out, "Warnings:");
            for warning in &self.warnings {
                let _ = writeln!(out, "  - {warning}");
            }
        }

        for (idx, vp) in self.viewports.iter().enumerate() {
            let _ = writeln!(
                out,
                "Viewport {} ({}): {} px wide · {} · content {}×{} px · captured {} px high",
                idx + 1,
                vp.label,
                vp.viewport_width,
                vp.appearance,
                vp.content_width,
                vp.content_height,
                vp.captured_height
            );
            write_readiness_line(&mut out, "  ", vp.readiness);
            if !vp.screenshot_included {
                let reason = vp
                    .screenshot_omitted_reason
                    .as_deref()
                    .unwrap_or("exceeded provider payload limit");
                let _ = writeln!(out, "  Screenshot: omitted ({reason})");
            }
            if vp.truncated || vp.horizontal_overflow {
                let mut flags = Vec::new();
                if vp.truncated {
                    flags.push(format!(
                        "truncated at {} px (full content height {} px)",
                        vp.captured_height, vp.content_height
                    ));
                }
                if vp.horizontal_overflow {
                    flags.push(format!(
                        "horizontal overflow ({} px > {} px viewport)",
                        vp.content_width, vp.viewport_width
                    ));
                }
                let _ = writeln!(out, "  Layout flags: {}", flags.join("; "));
            }
            write_diagnostic_lists(
                &mut out,
                "  ",
                &vp.warnings,
                &vp.exceptions,
                vp.exceptions_truncated,
                &vp.blocked_resources,
                vp.blocked_resources_truncated,
                &vp.missing_resources,
                vp.missing_resources_truncated,
                &vp.console,
                vp.console_truncated,
            );
        }

        out.trim_end().to_owned()
    }
}

fn write_readiness_line(out: &mut String, indent: &str, readiness: PreviewReadiness) {
    let mut extras = Vec::new();
    if readiness.timed_out {
        extras.push("timed out");
    }
    if readiness.chart_animation_suppressed {
        extras.push("Chart.js animation suppressed");
    }
    let suffix = if extras.is_empty() {
        String::new()
    } else {
        format!(" · {}", extras.join(" · "))
    };
    let _ = writeln!(
        out,
        "{indent}Readiness: {} ({} ms){suffix}",
        readiness.kind.label(),
        readiness.elapsed_ms
    );
}

#[allow(clippy::too_many_arguments)]
fn write_diagnostic_lists(
    out: &mut String,
    indent: &str,
    warnings: &[String],
    exceptions: &[PreviewScriptException],
    exceptions_truncated: bool,
    blocked_resources: &[PreviewResourceIssue],
    blocked_resources_truncated: bool,
    missing_resources: &[PreviewResourceIssue],
    missing_resources_truncated: bool,
    console: &[PreviewConsoleEntry],
    console_truncated: bool,
) {
    if !warnings.is_empty() {
        let _ = writeln!(out, "{indent}Warnings:");
        for warning in warnings {
            let _ = writeln!(out, "{indent}  - {warning}");
        }
    }

    if !exceptions.is_empty() {
        let suffix = if exceptions_truncated {
            ", truncated"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "{indent}Script exceptions ({}{suffix}):",
            exceptions.len()
        );
        for exc in exceptions {
            match (exc.line, exc.column) {
                (Some(line), Some(col)) => {
                    let _ = writeln!(out, "{indent}  - {} (line {line}:{col})", exc.message);
                }
                (Some(line), None) => {
                    let _ = writeln!(out, "{indent}  - {} (line {line})", exc.message);
                }
                _ => {
                    let _ = writeln!(out, "{indent}  - {}", exc.message);
                }
            }
        }
    }

    if !blocked_resources.is_empty() {
        let suffix = if blocked_resources_truncated {
            ", truncated"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "{indent}Blocked resources ({}{suffix}):",
            blocked_resources.len()
        );
        for issue in blocked_resources {
            let _ = writeln!(
                out,
                "{indent}  - [{}] {} ({})",
                issue.resource_type, issue.url, issue.reason
            );
        }
    }

    if !missing_resources.is_empty() {
        let suffix = if missing_resources_truncated {
            ", truncated"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "{indent}Missing resources ({}{suffix}):",
            missing_resources.len()
        );
        for issue in missing_resources {
            let _ = writeln!(
                out,
                "{indent}  - [{}] {} ({})",
                issue.resource_type, issue.url, issue.reason
            );
        }
    }

    if !console.is_empty() {
        let suffix = if console_truncated { ", truncated" } else { "" };
        let _ = writeln!(out, "{indent}Console ({}{suffix}):", console.len());
        for entry in console {
            let _ = writeln!(out, "{indent}  - [{}] {}", entry.level, entry.text);
        }
    }

    if warnings.is_empty()
        && exceptions.is_empty()
        && blocked_resources.is_empty()
        && missing_resources.is_empty()
        && console.is_empty()
    {
        let _ = writeln!(
            out,
            "{indent}Diagnostics: clean (no errors or blocked resources)"
        );
    }
}

/// Formats the short text label placed immediately before each screenshot image
/// (or omitted-screenshot note) in the MCP `preview_visual` tool result.
pub fn format_viewport_screenshot_label(
    index: usize,
    total: usize,
    vp: &PreviewViewportDiagnostics,
) -> String {
    let mut notes = Vec::new();
    if vp.truncated {
        notes.push(format!("truncated from {} px", vp.content_height));
    }
    if vp.horizontal_overflow {
        notes.push(format!("horizontal overflow ({} px)", vp.content_width));
    }
    if vp.readiness.timed_out {
        notes.push("readiness timed out".to_owned());
    }
    if !vp.screenshot_included {
        let reason = vp
            .screenshot_omitted_reason
            .as_deref()
            .unwrap_or("exceeded provider payload limit");
        notes.push(format!("screenshot omitted: {reason}"));
    }
    let suffix = if notes.is_empty() {
        String::new()
    } else {
        format!(" · {}", notes.join(" · "))
    };
    format!(
        "Screenshot {}/{total} · {} · {}×{} px · {}{suffix}",
        index + 1,
        vp.label,
        vp.viewport_width,
        vp.captured_height,
        vp.appearance
    )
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

/// Compact structured result returned by a successful `export_visual` Broker
/// Tool call (`#1238`, `#1211`).
///
/// Returns the prepared path inside Shaman-managed storage on the owning
/// Server and the authenticated reader-accessible download reference over the
/// existing connection — never raw HTML bytes.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ExportVisualResult {
    pub visual_id: VisualId,
    pub title: String,
    pub suggested_filename: String,
    pub prepared_path: String,
    pub download_path: String,
    pub visual_uri: String,
    pub byte_length: u64,
}

impl ExportVisualResult {
    /// Parses `output` as an [`ExportVisualResult`] JSON payload when present.
    pub fn parse(output: &str) -> Option<Self> {
        let trimmed = output.trim();
        if !trimmed.starts_with('{') {
            return None;
        }
        serde_json::from_str(trimmed).ok()
    }

    /// Concise one-line label for a collapsed export activity row.
    pub fn compact_summary(&self) -> String {
        let title = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            format!("Export visual · {}", self.suggested_filename)
        } else {
            format!("Export visual · {title}")
        }
    }

    /// Readable multi-line details for an expanded export activity row.
    pub fn expandable_details(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Title: {}", self.title);
        let _ = writeln!(out, "Filename: {}", self.suggested_filename);
        let _ = writeln!(out, "Visual ID: {}", self.visual_id);
        let _ = writeln!(out, "Size: {}", compact_bytes(self.byte_length));
        let _ = writeln!(out, "Download: {}", self.download_path);
        out.trim_end().to_owned()
    }
}

/// Compact one-line summary for a `shaman/export_visual` Tool Call row across
/// all states (active, completed, failed, interrupted).
pub fn format_export_visual_label(input: &str, output: &str) -> String {
    if let Some(exported) = ExportVisualResult::parse(output) {
        return exported.compact_summary();
    }
    if let Some(visual_id) = extract_compact_input_visual_id(input) {
        return format!("Export visual · {visual_id}");
    }
    let trimmed = input.trim();
    if trimmed.is_empty() {
        "Export visual".to_owned()
    } else {
        format!("Export visual · {trimmed}")
    }
}

/// Expandable details text for a `shaman/export_visual` Tool Call row,
/// returning `Some(formatted)` when `output` is structured export JSON, or
/// `None` so callers fall back to plain `output` (such as a refusal reason).
pub fn format_export_visual_details(output: &str) -> Option<String> {
    ExportVisualResult::parse(output).map(|exported| exported.expandable_details())
}

fn extract_compact_input_visual_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.starts_with('{')
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(id) = value.get("visual_id").and_then(serde_json::Value::as_str)
    {
        let id = id.trim();
        if !id.is_empty() {
            return Some(id.to_owned());
        }
    }
    None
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
            appearance: PreviewAppearance::Light,
            content_width: 920,
            content_height: 5100,
            captured_height: 4000,
            truncated: true,
            horizontal_overflow: true,
            readiness: None,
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
            viewports: vec![],
            payload_limited: false,
            screenshots_included: None,
            screenshots_omitted: None,
            payload_bytes: None,
            payload_limit_bytes: None,
        }
    }

    #[test]
    fn multi_viewport_diagnostics_parse_with_trailing_labels_and_format_all_flags() {
        let diag = PreviewVisualDiagnostics {
            preview_id: PreviewId::parse("pv_abcdef0123456789abcdef0123456789").unwrap(),
            viewport_width: 760,
            appearance: PreviewAppearance::Light,
            content_width: 760,
            content_height: 420,
            captured_height: 420,
            truncated: false,
            horizontal_overflow: true,
            readiness: Some(PreviewReadiness {
                kind: PreviewReadinessKind::ExplicitReady,
                elapsed_ms: 85,
                timed_out: false,
                chart_animation_suppressed: true,
            }),
            console: vec![],
            console_truncated: false,
            exceptions: vec![],
            exceptions_truncated: false,
            blocked_resources: vec![],
            blocked_resources_truncated: false,
            missing_resources: vec![],
            missing_resources_truncated: false,
            warnings: vec![
                "1 of 2 viewport screenshots (phone-dark) was omitted to stay within the provider payload limit."
                    .to_owned(),
            ],
            viewports: vec![
                PreviewViewportDiagnostics {
                    label: "desktop-light".to_owned(),
                    viewport_width: 760,
                    appearance: PreviewAppearance::Light,
                    content_width: 760,
                    content_height: 420,
                    captured_height: 420,
                    truncated: false,
                    horizontal_overflow: false,
                    readiness: PreviewReadiness {
                        kind: PreviewReadinessKind::ExplicitReady,
                        elapsed_ms: 85,
                        timed_out: false,
                        chart_animation_suppressed: true,
                    },
                    screenshot_included: true,
                    screenshot_bytes: 12_000,
                    screenshot_omitted_reason: None,
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                    warnings: vec![],
                },
                PreviewViewportDiagnostics {
                    label: "phone-dark".to_owned(),
                    viewport_width: 390,
                    appearance: PreviewAppearance::Dark,
                    content_width: 520,
                    content_height: 680,
                    captured_height: 680,
                    truncated: false,
                    horizontal_overflow: true,
                    readiness: PreviewReadiness {
                        kind: PreviewReadinessKind::Deadline,
                        elapsed_ms: 3_000,
                        timed_out: true,
                        chart_animation_suppressed: false,
                    },
                    screenshot_included: false,
                    screenshot_bytes: 3_500_000,
                    screenshot_omitted_reason: Some("exceeded provider payload limit".to_owned()),
                    console: vec![],
                    console_truncated: false,
                    exceptions: vec![],
                    exceptions_truncated: false,
                    blocked_resources: vec![],
                    blocked_resources_truncated: false,
                    missing_resources: vec![],
                    missing_resources_truncated: false,
                    warnings: vec![
                        "Content overflows horizontally (520 px > 390 px viewport).".to_owned(),
                    ],
                },
            ],
            payload_limited: true,
            screenshots_included: Some(1),
            screenshots_omitted: Some(1),
            payload_bytes: Some(18_000),
            payload_limit_bytes: Some(4 * 1024 * 1024),
        };

        let label_line_0 = format_viewport_screenshot_label(0, 2, &diag.viewports[0]);
        let label_line_1 = format_viewport_screenshot_label(1, 2, &diag.viewports[1]);
        assert_eq!(
            label_line_0,
            "Screenshot 1/2 · desktop-light · 760×420 px · light"
        );
        assert!(label_line_1.contains("Screenshot 2/2 · phone-dark · 390×680 px · dark"));
        assert!(label_line_1.contains("horizontal overflow (520 px)"));
        assert!(label_line_1.contains("readiness timed out"));
        assert!(label_line_1.contains("screenshot omitted"));

        // Providers that concatenate MCP text blocks append screenshot labels after JSON.
        let concatenated = format!(
            "{}\n{label_line_0}\n{label_line_1}",
            serde_json::to_string(&diag).expect("serialize multi-viewport diagnostics")
        );
        let parsed = PreviewVisualDiagnostics::parse(&concatenated)
            .expect("parse diagnostics with trailing screenshot labels");
        assert_eq!(parsed, diag);

        let compact = format_preview_visual_label("", &concatenated, None);
        assert_eq!(
            compact,
            "Preview visual · 2 viewports (760px light, 390px dark) · horizontal overflow (phone-dark) · 1 screenshot omitted (payload limit) · readiness timed out"
        );

        let expanded = format_preview_visual_diagnostics(&concatenated).expect("expandable");
        assert!(expanded.contains("Viewport 1 (desktop-light): 760 px wide · light"));
        assert!(
            expanded.contains("Readiness: shaman.ready() (85 ms) · Chart.js animation suppressed")
        );
        assert!(expanded.contains("Viewport 2 (phone-dark): 390 px wide · dark"));
        assert!(expanded.contains("Readiness: readiness deadline (3000 ms) · timed out"));
        assert!(expanded.contains("Screenshot: omitted (exceeded provider payload limit)"));
        assert!(expanded.contains("horizontal overflow (520 px > 390 px viewport)"));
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

    #[test]
    fn suggested_visual_export_filename_sanitizes_titles_and_reserved_names() {
        assert_eq!(
            suggested_visual_export_filename("Latency [p95] / Comparison"),
            "latency-p95-comparison.html"
        );
        assert_eq!(
            suggested_visual_export_filename("../../../etc/passwd"),
            "etc-passwd.html"
        );
        assert_eq!(suggested_visual_export_filename("CON"), "visual.html");
        assert_eq!(suggested_visual_export_filename("aux"), "visual.html");
        assert_eq!(suggested_visual_export_filename("   !!!   "), "visual.html");
        let long = "a".repeat(120);
        let derived = suggested_visual_export_filename(&long);
        assert_eq!(derived.len(), 64 + ".html".len());
        assert!(derived.ends_with(".html"));
    }

    #[test]
    fn export_visual_compact_summary_and_details_keep_raw_html_out() {
        let session_id = SessionId::new();
        let visual_id = VisualId::parse("vis_abcdef0123456789abcdef0123456789").unwrap();
        let download = session_visual_export_path(session_id, &visual_id);
        let result = ExportVisualResult {
            visual_id: visual_id.clone(),
            title: "Benchmark latency".to_owned(),
            suggested_filename: suggested_visual_export_filename("Benchmark latency"),
            prepared_path: "/managed/visual-exports/benchmark-latency.html".to_owned(),
            download_path: download.clone(),
            visual_uri: visual_id.uri(),
            byte_length: 4096,
        };
        let json = serde_json::to_string(&result).expect("serialize export result");
        assert_eq!(
            format_export_visual_label("", &json),
            "Export visual · Benchmark latency"
        );
        let details = format_export_visual_details(&json).expect("formats details");
        assert!(details.contains("Title: Benchmark latency"));
        assert!(details.contains("Filename: benchmark-latency.html"));
        assert!(details.contains("Size: 4.0 KiB"));
        assert!(details.contains(&format!("Download: {download}")));
        assert!(!details.contains("/managed/visual-exports"));
    }
}
