//! `read_visual_guide`: the provider-neutral Broker Tool through which any
//! Agent retrieves Shaman's concise visual authoring index and focused topic
//! guides without coupling discovery to provider-owned skills (issues #1217,
//! #1236).
//!
//! Reviewed guide snapshots live under `assets/visual-guides/` alongside a
//! checked-in `manifest.json` pinning byte lengths, SHA-256 hashes, source
//! provenance, and retained third-party notices (`NOTICES.md`). `build.rs`
//! embeds every file at compile time so lookups perform zero runtime network
//! or filesystem fetches and fail closed if snapshot verification ever fails.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    sync::{Arc, OnceLock},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{BrokerTool, BrokerTools, ToolCall, ToolRefusal, takes_only};
use crate::{
    broker::BrokerProfile, preview_browser::manifest::is_valid_sha256_hex,
    visual_preview::sha256_hex,
};

const SUPPORTED_SCHEMA_VERSION: u32 = 1;
const MANIFEST_FILENAME: &str = "manifest.json";

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/visual_guides_embedded.rs"));
}

const DESCRIPTION_WITH_HTML: &str = "\
Read concise Shaman visual authoring guidance by topic. Call with no `topic` (or \
`topic: \"index\"`) to list available topics, or pass a focused topic ID such as \"mermaid\", \
\"design\", \"interaction\", \"animation\", \"theme\", \"sizing\", \"isolation\", \"preview\", \
\"publish\", \"libraries\", or an individual bundled library (\"chartjs\", \"motion\", \"d3\", \
\"lucide\", \"three\", \"katex\"). Prefer clear prose or tables for simple answers, use Mermaid \
when a diagram fits, volunteer interactive HTML visuals for comparisons or exploration that \
benefit from them, and honour explicit user preferences. Available in every session mode \
(ordinary, read-only, planning, Sidekick, subagent, and remote).";

const DESCRIPTION_MERMAID_ONLY: &str = "\
Read concise Shaman visual authoring guidance by topic. Call with no `topic` (or \
`topic: \"index\"`) to list available topics, or pass \"mermaid\" for the verified portable \
Mermaid subset, client renderer limitations, and source fallback behaviour. Prefer clear prose or \
tables for simple answers, volunteer Mermaid when it clarifies relationships or flows, and honour \
explicit user preferences. Available in every session mode (ordinary, read-only, planning, \
Sidekick, subagent, and remote), including when HTML visual authoring (`visuals.previewBrowser`) \
is disabled.";

pub(super) fn description(profile: BrokerProfile) -> &'static str {
    if profile.html_authoring_enabled() {
        DESCRIPTION_WITH_HTML
    } else {
        DESCRIPTION_MERMAID_ONLY
    }
}

pub(super) fn input_schema(profile: BrokerProfile) -> Value {
    let topic_description = if profile.html_authoring_enabled() {
        "Topic ID to read (for example \"mermaid\", \"design\", \"theme\", \"sizing\", \
         \"preview\", \"publish\", \"libraries\", or a per-library topic such as \"chartjs\" or \
         \"three\"). Omit or pass \"index\" for the concise topic index."
    } else {
        "Topic ID to read (for example \"mermaid\"). Omit or pass \"index\" for the concise topic index."
    };
    json!({
        "type": "object",
        "properties": {
            "topic": {
                "type": "string",
                "description": topic_description,
            },
        },
        "additionalProperties": false,
    })
}

const INDEX_SUMMARY_WITH_HTML: &str = "\
Prefer clear prose or Markdown tables for simple answers, volunteer a Mermaid diagram when it \
clarifies relationships, flows, states, or interactions, volunteer an interactive HTML visual \
when comparisons, exploration, animation, or bespoke layouts meaningfully clarify the answer, and \
honour explicit user requests for plain text or a specific format.";

const INDEX_SUMMARY_MERMAID_ONLY: &str = "\
Prefer clear prose or Markdown tables for simple answers. Volunteer a Mermaid diagram when it \
clarifies relationships, flows, states, or interactions, and honour explicit user requests for \
plain text or a specific format.";

/// Failure when loading or verifying the embedded visual guide snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GuideCatalogError(pub(crate) String);

impl fmt::Display for GuideCatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GuideCatalogError {}

/// Checked-in manifest parsed from `assets/visual-guides/manifest.json`.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
struct GuideManifest {
    schema_version: u32,
    notices: GuideNoticesSpec,
    topics: Vec<GuideTopicSpec>,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
struct GuideNoticesSpec {
    file: String,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
struct GuideLibraryPin {
    id: String,
    version: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
struct GuideProvenanceSpec {
    source_kind: String,
    review_notes: String,
    #[serde(default)]
    source_doc_url: Option<String>,
    #[serde(default)]
    source_doc_revision: Option<String>,
    #[serde(default)]
    source_doc_sha256: Option<String>,
    #[serde(default)]
    upstream_url: Option<String>,
    #[serde(default)]
    upstream_revision: Option<String>,
    #[serde(default)]
    upstream_sha256: Option<String>,
    license_spdx: String,
    attribution: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
struct GuideTopicSpec {
    id: String,
    title: String,
    summary: String,
    category: String,
    requires_html_authoring: bool,
    #[serde(default)]
    aliases: Vec<String>,
    file: String,
    bytes: u64,
    sha256: String,
    #[serde(default)]
    library: Option<GuideLibraryPin>,
    provenance: GuideProvenanceSpec,
}

/// Verified runtime entry for one built-in visual guide topic.
#[derive(Clone, Debug)]
struct VerifiedGuideTopic {
    spec: GuideTopicSpec,
    content: &'static str,
}

impl VerifiedGuideTopic {
    fn is_available(&self, html_authoring_enabled: bool) -> bool {
        !self.spec.requires_html_authoring || html_authoring_enabled
    }

    fn matches(&self, query: &str) -> bool {
        self.spec.id.eq_ignore_ascii_case(query)
            || self
                .spec
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(query))
    }
}

#[derive(Debug)]
struct CatalogReady {
    topics: Vec<VerifiedGuideTopic>,
    #[cfg(test)]
    notices: &'static str,
}

#[derive(Debug)]
enum CatalogState {
    Ready(CatalogReady),
    Failed(String),
}

/// Immutable, integrity-verified catalog of reviewed visual guide snapshots
/// embedded into the Shaman binary at compile time.
#[derive(Clone, Debug)]
pub(crate) struct VisualGuideCatalog {
    state: Arc<CatalogState>,
}

impl VisualGuideCatalog {
    /// Returns the verified visual guide catalog compiled into this server.
    ///
    /// Fails closed rather than panicking server startup if embedded snapshot
    /// verification ever fails.
    pub(crate) fn bundled() -> &'static Self {
        static BUNDLED: OnceLock<VisualGuideCatalog> = OnceLock::new();
        BUNDLED.get_or_init(|| {
            match Self::from_embedded_slice(embedded::EMBEDDED_VISUAL_GUIDE_FILES) {
                Ok(catalog) => catalog,
                Err(error) => {
                    tracing::error!(
                        "bundled visual guide snapshot catalog failed verification; refusing \
                         read_visual_guide lookups: {error}"
                    );
                    Self::failed(error.0)
                }
            }
        })
    }

    fn failed(reason: impl Into<String>) -> Self {
        Self {
            state: Arc::new(CatalogState::Failed(reason.into())),
        }
    }

    #[cfg(test)]
    fn verify_ready(&self) -> Result<(), GuideCatalogError> {
        match self.state.as_ref() {
            CatalogState::Ready(_) => Ok(()),
            CatalogState::Failed(reason) => Err(GuideCatalogError(reason.clone())),
        }
    }

    fn from_embedded_slice(files: &[(&str, &'static [u8])]) -> Result<Self, GuideCatalogError> {
        let mut map: HashMap<&str, &'static [u8]> = HashMap::with_capacity(files.len());
        for &(rel, data) in files {
            map.insert(rel, data);
        }

        let manifest_bytes = map.get(MANIFEST_FILENAME).copied().ok_or_else(|| {
            GuideCatalogError(format!(
                "bundled visual guide manifest `{MANIFEST_FILENAME}` is missing"
            ))
        })?;
        let manifest_str = std::str::from_utf8(manifest_bytes).map_err(|err| {
            GuideCatalogError(format!("visual guide manifest is not valid UTF-8: {err}"))
        })?;
        let manifest: GuideManifest = serde_json::from_str(manifest_str).map_err(|err| {
            GuideCatalogError(format!("invalid visual guide manifest JSON: {err}"))
        })?;

        if manifest.schema_version != SUPPORTED_SCHEMA_VERSION {
            return Err(GuideCatalogError(format!(
                "unsupported visual guide manifest schema_version {} (expected {SUPPORTED_SCHEMA_VERSION})",
                manifest.schema_version
            )));
        }
        if manifest.topics.is_empty() {
            return Err(GuideCatalogError(
                "visual guide manifest must declare at least one topic".to_owned(),
            ));
        }

        if !is_safe_rel_path(&manifest.notices.file)
            || !is_valid_sha256_hex(&manifest.notices.sha256)
            || manifest.notices.bytes == 0
        {
            return Err(GuideCatalogError(
                "visual guide manifest has invalid `notices` metadata".to_owned(),
            ));
        }
        let notices_bytes = map
            .get(manifest.notices.file.as_str())
            .copied()
            .ok_or_else(|| {
                GuideCatalogError(format!(
                    "visual guide notices file `{}` is missing",
                    manifest.notices.file
                ))
            })?;
        verify_snapshot_bytes(
            &manifest.notices.file,
            notices_bytes,
            manifest.notices.bytes,
            &manifest.notices.sha256,
        )?;
        let _notices_text = std::str::from_utf8(notices_bytes).map_err(|err| {
            GuideCatalogError(format!(
                "visual guide notices `{}` is not valid UTF-8: {err}",
                manifest.notices.file
            ))
        })?;

        let mut seen_lookup_keys = HashSet::new();
        let mut topics = Vec::with_capacity(manifest.topics.len());

        for spec in manifest.topics {
            if !is_safe_topic_id(&spec.id) {
                return Err(GuideCatalogError(format!(
                    "invalid visual guide topic id `{}`",
                    spec.id
                )));
            }
            if !seen_lookup_keys.insert(spec.id.to_ascii_lowercase()) {
                return Err(GuideCatalogError(format!(
                    "duplicate visual guide topic id or alias `{}`",
                    spec.id
                )));
            }
            if spec.title.trim().is_empty() || spec.summary.trim().is_empty() {
                return Err(GuideCatalogError(format!(
                    "visual guide topic `{}` must have non-empty title and summary",
                    spec.id
                )));
            }
            if !matches!(
                spec.category.as_str(),
                "diagrams" | "authoring" | "runtime" | "workflow" | "libraries"
            ) {
                return Err(GuideCatalogError(format!(
                    "visual guide topic `{}` has unsupported category `{}`",
                    spec.id, spec.category
                )));
            }
            for alias in &spec.aliases {
                if !is_safe_topic_id(alias) {
                    return Err(GuideCatalogError(format!(
                        "visual guide topic `{}` has invalid alias `{alias}`",
                        spec.id
                    )));
                }
                if !seen_lookup_keys.insert(alias.to_ascii_lowercase()) {
                    return Err(GuideCatalogError(format!(
                        "visual guide topic `{}` alias `{alias}` collides with another id or alias",
                        spec.id
                    )));
                }
            }
            if !is_safe_rel_path(&spec.file)
                || !is_valid_sha256_hex(&spec.sha256)
                || spec.bytes == 0
            {
                return Err(GuideCatalogError(format!(
                    "visual guide topic `{}` has invalid file or hash metadata",
                    spec.id
                )));
            }
            if spec.provenance.review_notes.trim().is_empty()
                || spec.provenance.license_spdx.trim().is_empty()
                || spec.provenance.attribution.trim().is_empty()
            {
                return Err(GuideCatalogError(format!(
                    "visual guide topic `{}` must carry provenance review notes, licence SPDX, \
                     and attribution",
                    spec.id
                )));
            }
            if let Some(url) = &spec.provenance.upstream_url
                && !url.starts_with("https://")
            {
                return Err(GuideCatalogError(format!(
                    "visual guide topic `{}` upstream_url `{url}` must be HTTPS",
                    spec.id
                )));
            }
            if let Some(sha) = &spec.provenance.upstream_sha256
                && !is_valid_sha256_hex(sha)
            {
                return Err(GuideCatalogError(format!(
                    "visual guide topic `{}` upstream_sha256 is not valid SHA-256 hex",
                    spec.id
                )));
            }
            let requires_source_doc = matches!(
                spec.provenance.source_kind.as_str(),
                "official_skill" | "official_llm_docs" | "official_library_docs"
            );
            if requires_source_doc || spec.provenance.source_doc_url.is_some() {
                let valid = spec
                    .provenance
                    .source_doc_url
                    .as_deref()
                    .is_some_and(|url| url.starts_with("https://"));
                if !valid {
                    return Err(GuideCatalogError(format!(
                        "visual guide topic `{}` must declare an HTTPS source_doc_url for \
                         source_kind `{}`",
                        spec.id, spec.provenance.source_kind
                    )));
                }
            }
            if requires_source_doc || spec.provenance.source_doc_revision.is_some() {
                let valid = spec
                    .provenance
                    .source_doc_revision
                    .as_deref()
                    .is_some_and(|rev| !rev.trim().is_empty());
                if !valid {
                    return Err(GuideCatalogError(format!(
                        "visual guide topic `{}` must declare a non-empty source_doc_revision for \
                         source_kind `{}`",
                        spec.id, spec.provenance.source_kind
                    )));
                }
            }
            if requires_source_doc || spec.provenance.source_doc_sha256.is_some() {
                let valid = spec
                    .provenance
                    .source_doc_sha256
                    .as_deref()
                    .is_some_and(is_valid_sha256_hex);
                if !valid {
                    return Err(GuideCatalogError(format!(
                        "visual guide topic `{}` must declare a valid lowercase SHA-256 \
                         source_doc_sha256 for source_kind `{}`",
                        spec.id, spec.provenance.source_kind
                    )));
                }
            }

            let raw_bytes = map.get(spec.file.as_str()).copied().ok_or_else(|| {
                GuideCatalogError(format!(
                    "visual guide topic `{}` is missing checked-in snapshot `{}`",
                    spec.id, spec.file
                ))
            })?;
            verify_snapshot_bytes(&spec.file, raw_bytes, spec.bytes, &spec.sha256)?;
            let text = std::str::from_utf8(raw_bytes).map_err(|err| {
                GuideCatalogError(format!(
                    "visual guide snapshot `{}` is not valid UTF-8: {err}",
                    spec.file
                ))
            })?;
            if text.trim().is_empty() {
                return Err(GuideCatalogError(format!(
                    "visual guide snapshot `{}` is empty",
                    spec.file
                )));
            }
            if text.contains("```") {
                return Err(GuideCatalogError(format!(
                    "visual guide snapshot `{}` contains a fenced code block (worked examples \
                     must be omitted)",
                    spec.file
                )));
            }

            topics.push(VerifiedGuideTopic {
                spec,
                content: text,
            });
        }

        Ok(Self {
            state: Arc::new(CatalogState::Ready(CatalogReady {
                topics,
                #[cfg(test)]
                notices: _notices_text,
            })),
        })
    }

    fn ready(&self) -> Result<&CatalogReady, ToolRefusal> {
        match self.state.as_ref() {
            CatalogState::Ready(ready) => Ok(ready),
            CatalogState::Failed(reason) => Err(ToolRefusal::new(format!(
                "Built-in visual guide snapshots failed integrity verification: {reason}"
            ))),
        }
    }
}

fn verify_snapshot_bytes(
    label: &str,
    data: &[u8],
    expected_bytes: u64,
    expected_sha256: &str,
) -> Result<(), GuideCatalogError> {
    if data.contains(&b'\r') {
        return Err(GuideCatalogError(format!(
            "visual guide snapshot `{label}` contains CR bytes; expected LF-only"
        )));
    }
    if data.len() as u64 != expected_bytes {
        return Err(GuideCatalogError(format!(
            "visual guide snapshot `{label}` byte length mismatch (expected {expected_bytes}, \
             got {})",
            data.len()
        )));
    }
    let actual = sha256_hex(data);
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(GuideCatalogError(format!(
            "visual guide snapshot `{label}` SHA-256 mismatch (expected {expected_sha256}, \
             got {actual})"
        )));
    }
    Ok(())
}

fn is_safe_topic_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_safe_rel_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\0')
        && !path.contains(':')
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

#[derive(Serialize)]
struct TopicSummary<'a> {
    id: &'a str,
    title: &'a str,
    summary: &'a str,
    category: &'a str,
}

#[derive(Serialize)]
struct GuideIndexAnswer<'a> {
    kind: &'static str,
    topic: &'static str,
    summary: &'static str,
    html_authoring_enabled: bool,
    topics: Vec<TopicSummary<'a>>,
    guidance: String,
}

#[derive(Serialize)]
struct TopicProvenanceAnswer<'a> {
    source_kind: &'a str,
    license_spdx: &'a str,
    attribution: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_doc_url: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_doc_revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_doc_sha256: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upstream_revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    library_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    library_version: Option<&'a str>,
}

#[derive(Serialize)]
struct GuideTopicAnswer<'a> {
    kind: &'static str,
    topic: &'a str,
    title: &'a str,
    summary: &'a str,
    category: &'a str,
    content: &'a str,
    provenance: TopicProvenanceAnswer<'a>,
}

fn available_topics(
    ready: &CatalogReady,
    profile: BrokerProfile,
) -> impl Iterator<Item = &VerifiedGuideTopic> {
    let html_enabled = profile.html_authoring_enabled();
    ready
        .topics
        .iter()
        .filter(move |topic| topic.is_available(html_enabled))
}

fn index_answer(ready: &CatalogReady, profile: BrokerProfile) -> Value {
    let html_authoring_enabled = profile.html_authoring_enabled();
    let summary = if html_authoring_enabled {
        INDEX_SUMMARY_WITH_HTML
    } else {
        INDEX_SUMMARY_MERMAID_ONLY
    };
    let topics: Vec<TopicSummary<'_>> = available_topics(ready, profile)
        .map(|topic| TopicSummary {
            id: topic.spec.id.as_str(),
            title: topic.spec.title.as_str(),
            summary: topic.spec.summary.as_str(),
            category: topic.spec.category.as_str(),
        })
        .collect();
    let mut guidance = format!("# Shaman visual guide\n\n{summary}\n\n## Available topics\n");
    for topic in &topics {
        guidance.push_str(&format!(
            "- `{}` — {}: {}\n",
            topic.id, topic.title, topic.summary
        ));
    }
    guidance
        .push_str("\nCall `read_visual_guide` with a `topic` ID above to read focused guidance.");
    serde_json::to_value(GuideIndexAnswer {
        kind: "index",
        topic: "index",
        summary,
        html_authoring_enabled,
        topics,
        guidance,
    })
    .expect("visual guide index always serializes")
}

fn topic_answer(topic: &VerifiedGuideTopic) -> Value {
    let provenance = TopicProvenanceAnswer {
        source_kind: topic.spec.provenance.source_kind.as_str(),
        license_spdx: topic.spec.provenance.license_spdx.as_str(),
        attribution: topic.spec.provenance.attribution.as_str(),
        source_doc_url: topic.spec.provenance.source_doc_url.as_deref(),
        source_doc_revision: topic.spec.provenance.source_doc_revision.as_deref(),
        source_doc_sha256: topic.spec.provenance.source_doc_sha256.as_deref(),
        upstream_revision: topic.spec.provenance.upstream_revision.as_deref(),
        library_id: topic.spec.library.as_ref().map(|lib| lib.id.as_str()),
        library_version: topic.spec.library.as_ref().map(|lib| lib.version.as_str()),
    };
    serde_json::to_value(GuideTopicAnswer {
        kind: "topic",
        topic: topic.spec.id.as_str(),
        title: topic.spec.title.as_str(),
        summary: topic.spec.summary.as_str(),
        category: topic.spec.category.as_str(),
        content: topic.content,
        provenance,
    })
    .expect("visual guide topic always serializes")
}

impl BrokerTools {
    /// Answers `read_visual_guide`: returns the concise topic index when
    /// `topic` is omitted or `"index"`, returns the matching topic guide when
    /// available for the caller's profile, or refuses unknown/unavailable
    /// topics with actionable guidance naming the available topic IDs.
    pub(super) fn read_visual_guide(&self, call: &ToolCall) -> Result<Value, ToolRefusal> {
        let tool = BrokerTool::ReadVisualGuide;
        takes_only(tool, &call.arguments, &["topic"])?;

        let requested = match call.arguments.get("topic") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("index") {
                    None
                } else {
                    Some(trimmed)
                }
            }
            Some(_) => {
                return Err(ToolRefusal::new(
                    "read_visual_guide's `topic` must be a string (or omitted for the topic index).",
                ));
            }
        };

        let ready = VisualGuideCatalog::bundled().ready()?;
        let Some(query) = requested else {
            return Ok(index_answer(ready, call.profile));
        };

        let html_enabled = call.profile.html_authoring_enabled();
        if let Some(topic) = ready.topics.iter().find(|topic| topic.matches(query)) {
            if topic.is_available(html_enabled) {
                return Ok(topic_answer(topic));
            }
            let available = available_topic_list(ready, call.profile);
            return Err(ToolRefusal::new(format!(
                "Visual guide topic `{}` is unavailable because HTML visual authoring is disabled \
                 on this server (`visuals.previewBrowser` is `disabled`). Available topics: \
                 {available}. Call `read_visual_guide` with no `topic` (or `topic: \"index\"`) for \
                 the topic index.",
                topic.spec.id
            )));
        }

        let available = available_topic_list(ready, call.profile);
        Err(ToolRefusal::new(format!(
            "Unknown visual guide topic `{query}`. Available topics: {available}. Call \
             `read_visual_guide` with no `topic` (or `topic: \"index\"`) for the topic index."
        )))
    }
}

fn available_topic_list(ready: &CatalogReady, profile: BrokerProfile) -> String {
    available_topics(ready, profile)
        .map(|topic| topic.spec.id.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::PreviewBrowserMode,
        visual_preview::{
            BundledLibraryCatalog, DEFAULT_VIEWPORT_WIDTH_PX, MAX_CAPTURE_HEIGHT_PX,
            MAX_EMBEDDED_IMAGE_BYTES, MAX_HTML_FILE_BYTES, MAX_INLINE_HTML_BYTES,
            MAX_PREVIEW_VIEWPORTS, MAX_VIEWPORT_WIDTH_PX, MIN_VIEWPORT_WIDTH_PX,
        },
    };

    /// Complete set of 65 documented `--shaman-*` CSS custom properties
    /// populated by `crates/shaman-desktop/src/visuals/theme_css.rs`.
    const EXPECTED_SHAMAN_THEME_VARS: &[&str] = &[
        "--shaman-appearance",
        "--shaman-bg",
        "--shaman-bg-subtle",
        "--shaman-bg-elevated",
        "--shaman-bg-muted",
        "--shaman-bg-accent",
        "--shaman-bg-inverse",
        "--shaman-fg",
        "--shaman-fg-muted",
        "--shaman-fg-subtle",
        "--shaman-fg-accent",
        "--shaman-fg-inverse",
        "--shaman-border",
        "--shaman-border-subtle",
        "--shaman-border-strong",
        "--shaman-border-focus",
        "--shaman-accent",
        "--shaman-info",
        "--shaman-info-bg",
        "--shaman-info-border",
        "--shaman-info-icon",
        "--shaman-success",
        "--shaman-success-bg",
        "--shaman-success-border",
        "--shaman-success-icon",
        "--shaman-warning",
        "--shaman-warning-bg",
        "--shaman-warning-border",
        "--shaman-warning-icon",
        "--shaman-danger",
        "--shaman-danger-bg",
        "--shaman-danger-border",
        "--shaman-danger-icon",
        "--shaman-chart-1",
        "--shaman-chart-2",
        "--shaman-chart-3",
        "--shaman-chart-4",
        "--shaman-chart-5",
        "--shaman-chart-6",
        "--shaman-chart-errands",
        "--shaman-chart-muted",
        "--shaman-chart-grid",
        "--shaman-font-sans",
        "--shaman-font-mono",
        "--shaman-text-xs",
        "--shaman-text-sm",
        "--shaman-text-base",
        "--shaman-text-md",
        "--shaman-text-lg",
        "--shaman-text-xl",
        "--shaman-leading-tight",
        "--shaman-leading-normal",
        "--shaman-space-1",
        "--shaman-space-2",
        "--shaman-space-3",
        "--shaman-space-4",
        "--shaman-space-5",
        "--shaman-space-6",
        "--shaman-space-8",
        "--shaman-radius-xs",
        "--shaman-radius-sm",
        "--shaman-radius-md",
        "--shaman-radius-lg",
        "--shaman-radius-xl",
        "--shaman-radius-full",
    ];

    fn ready_bundled() -> &'static CatalogReady {
        VisualGuideCatalog::bundled()
            .ready()
            .expect("bundled visual guide catalog verifies cleanly")
    }

    #[test]
    fn bundled_guide_catalog_verifies_every_snapshot_and_omits_worked_examples() {
        let catalog = VisualGuideCatalog::bundled();
        catalog
            .verify_ready()
            .expect("embedded visual guide manifest and snapshots pass SHA-256 verification");
        let ready = ready_bundled();
        assert!(!ready.notices.trim().is_empty());

        for required in [
            "mermaid",
            "design",
            "interaction",
            "animation",
            "theme",
            "sizing",
            "isolation",
            "preview",
            "publish",
            "libraries",
            "chartjs",
            "motion",
            "d3",
            "lucide",
            "three",
            "katex",
        ] {
            let topic = ready
                .topics
                .iter()
                .find(|t| t.spec.id == required)
                .unwrap_or_else(|| panic!("missing required visual guide topic `{required}`"));
            assert!(
                !topic.content.contains("```"),
                "topic `{required}` must omit worked example code fences per #1211/#1236"
            );
            assert!(
                !topic.content.contains('\r'),
                "topic `{required}` must be LF-only"
            );
        }
    }

    #[test]
    fn tampered_guide_snapshot_fails_closed_on_hash_or_crlf_mismatch() {
        let good_md = b"# Design\n\nFlexible guidance.\n";
        let good_notices = b"# Notices\n";
        let manifest: &'static str = json!({
            "schema_version": 1,
            "notices": {
                "file": "NOTICES.md",
                "bytes": good_notices.len(),
                "sha256": sha256_hex(good_notices),
            },
            "topics": [{
                "id": "design",
                "title": "Design",
                "summary": "Design summary",
                "category": "authoring",
                "requires_html_authoring": true,
                "aliases": ["style"],
                "file": "topics/design.md",
                "bytes": good_md.len(),
                "sha256": sha256_hex(good_md),
                "provenance": {
                    "source_kind": "shaman_original",
                    "review_notes": "Reviewed.",
                    "license_spdx": "MIT",
                    "attribution": "Shaman Contributors",
                },
            }],
        })
        .to_string()
        .leak();

        let valid = VisualGuideCatalog::from_embedded_slice(&[
            ("manifest.json", manifest.as_bytes()),
            ("NOTICES.md", good_notices),
            ("topics/design.md", good_md),
        ]);
        assert!(valid.is_ok(), "valid snapshot verifies: {valid:?}");

        let tampered = VisualGuideCatalog::from_embedded_slice(&[
            ("manifest.json", manifest.as_bytes()),
            ("NOTICES.md", good_notices),
            ("topics/design.md", b"# Design\n\nTampered content!\n"),
        ]);
        let err = tampered.expect_err("tampered snapshot must fail verification");
        assert!(
            err.0.contains("mismatch"),
            "expected length or SHA-256 mismatch error, got: {err}"
        );

        let crlf = b"# Design\r\n\r\nFlexible guidance.\r\n";
        let crlf_manifest: &'static str = json!({
            "schema_version": 1,
            "notices": {
                "file": "NOTICES.md",
                "bytes": good_notices.len(),
                "sha256": sha256_hex(good_notices),
            },
            "topics": [{
                "id": "design",
                "title": "Design",
                "summary": "Design summary",
                "category": "authoring",
                "requires_html_authoring": true,
                "aliases": [],
                "file": "topics/design.md",
                "bytes": crlf.len(),
                "sha256": sha256_hex(crlf),
                "provenance": {
                    "source_kind": "shaman_original",
                    "review_notes": "Reviewed.",
                    "license_spdx": "MIT",
                    "attribution": "Shaman Contributors",
                },
            }],
        })
        .to_string()
        .leak();
        let crlf_err = VisualGuideCatalog::from_embedded_slice(&[
            ("manifest.json", crlf_manifest.as_bytes()),
            ("NOTICES.md", good_notices),
            ("topics/design.md", crlf),
        ])
        .expect_err("CRLF bytes must be rejected");
        assert!(crlf_err.0.contains("CR bytes"), "{crlf_err}");
    }

    #[test]
    fn per_library_topics_align_one_for_one_with_bundled_library_manifest() {
        let ready = ready_bundled();
        let libs_manifest = BundledLibraryCatalog::bundled()
            .manifest()
            .expect("bundled library catalog is ready");

        for lib in &libs_manifest.libraries {
            let topic = ready
                .topics
                .iter()
                .find(|t| t.spec.library.as_ref().is_some_and(|pin| pin.id == lib.id))
                .unwrap_or_else(|| {
                    panic!(
                        "bundled library `{}` must have a dedicated visual guide topic",
                        lib.id
                    )
                });
            let pin = topic.spec.library.as_ref().expect("library pin");
            assert_eq!(
                pin.version, lib.version,
                "guide topic `{}` version must match assets/visual-libs/manifest.json",
                topic.spec.id
            );
            assert!(
                topic.spec.requires_html_authoring,
                "library topic `{}` must require HTML authoring",
                topic.spec.id
            );
            assert_eq!(
                topic.spec.provenance.upstream_sha256.as_deref(),
                Some(lib.upstream.tarball_sha256.as_str()),
                "guide topic `{}` must pin exact upstream tarball SHA-256",
                topic.spec.id
            );
            assert_eq!(
                topic.spec.provenance.license_spdx, lib.license.spdx,
                "guide topic `{}` must retain library licence SPDX",
                topic.spec.id
            );
            assert_eq!(
                topic.spec.provenance.attribution, lib.license.attribution,
                "guide topic `{}` must retain library attribution",
                topic.spec.id
            );
            assert!(
                topic.content.contains(&lib.version),
                "guide topic `{}` content must name pinned version {}",
                topic.spec.id,
                lib.version
            );
            assert!(
                topic.content.contains(&lib.entrypoint),
                "guide topic `{}` content must document entrypoint `{}`",
                topic.spec.id,
                lib.entrypoint
            );
            assert!(
                ready.notices.contains(&lib.license.attribution),
                "NOTICES.md must retain attribution for `{}`",
                lib.id
            );
        }
    }

    #[test]
    fn index_and_description_advertise_only_available_capabilities() {
        let ready = ready_bundled();
        let enabled_profile = BrokerProfile::CONFINED;
        let disabled_profile =
            BrokerProfile::CONFINED.with_preview_browser(PreviewBrowserMode::Disabled);

        let enabled = index_answer(ready, enabled_profile);
        assert_eq!(enabled["kind"], json!("index"));
        assert_eq!(enabled["topic"], json!("index"));
        assert_eq!(enabled["html_authoring_enabled"], json!(true));
        let enabled_ids: Vec<&str> = enabled["topics"]
            .as_array()
            .expect("topics array")
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert!(enabled_ids.contains(&"mermaid"));
        assert!(enabled_ids.contains(&"design"));
        assert!(enabled_ids.contains(&"chartjs"));
        assert!(enabled_ids.contains(&"three"));
        assert!(enabled_ids.contains(&"publish"));
        assert!(description(enabled_profile).contains("interactive HTML visuals"));
        assert!(description(enabled_profile).contains("chartjs"));

        let disabled = index_answer(ready, disabled_profile);
        assert_eq!(disabled["html_authoring_enabled"], json!(false));
        let disabled_ids: Vec<&str> = disabled["topics"]
            .as_array()
            .expect("topics array")
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert_eq!(disabled_ids, vec!["mermaid"]);
        assert!(
            !description(disabled_profile).contains("chartjs")
                && !description(disabled_profile).contains("design"),
            "disabled description must advertise only available capabilities: {}",
            description(disabled_profile)
        );
    }

    #[test]
    fn theme_sizing_design_isolation_preview_and_publish_topics_match_runtime_contracts() {
        let ready = ready_bundled();
        let content_of = |id: &str| -> &str {
            ready
                .topics
                .iter()
                .find(|t| t.spec.id == id)
                .unwrap_or_else(|| panic!("missing topic `{id}`"))
                .content
        };

        // Theme topic documents every single `--shaman-*` CSS variable and live theme event.
        assert_eq!(EXPECTED_SHAMAN_THEME_VARS.len(), 65);
        let theme = content_of("theme");
        assert!(theme.contains("All 65 variables"), "theme guide count");
        for &var in EXPECTED_SHAMAN_THEME_VARS {
            assert!(
                theme.contains(var),
                "theme guide missing documented CSS variable `{var}`"
            );
        }
        for required in [
            "data-shaman-theme",
            "shaman-theme-change",
            "window.shaman.appearance",
            "prefers-color-scheme",
        ] {
            assert!(theme.contains(required), "theme guide missing `{required}`");
        }

        // D3 topic uses the exact vendored `d3.Delaunay` / `d3.Voronoi` export names.
        let d3 = content_of("d3");
        assert!(d3.contains("d3.Delaunay") && d3.contains("d3.Voronoi"));
        assert!(!d3.contains("d3.delaunay"));

        // Three.js topic pins its reviewed official `docs/llms.txt` source snapshot.
        let three_topic = ready
            .topics
            .iter()
            .find(|t| t.spec.id == "three")
            .expect("three topic");
        assert_eq!(three_topic.spec.provenance.source_kind, "official_llm_docs");
        assert!(three_topic.spec.provenance.source_doc_url.is_some());
        assert!(three_topic.spec.provenance.source_doc_revision.is_some());
        assert!(three_topic.spec.provenance.source_doc_sha256.is_some());

        // Design topic covers flexible advice, contrast, labels, responsive sizing, reduced motion,
        // stills, playback controls, and encourages departures.
        let design = content_of("design");
        for required in [
            "flexible",
            "Depart freely",
            "WCAG AA",
            "prefers-reduced-motion: reduce",
            "still preview",
            "playback controls",
            "prose or Markdown tables",
            "Mermaid",
        ] {
            assert!(
                design.contains(required),
                "design guide missing `{required}`"
            );
        }

        // Sizing topic matches visual_preview viewport bounds and all 10 rejected VH units.
        let sizing = content_of("sizing");
        for unit in [
            "vh", "dvh", "svh", "lvh", "vb", "dvb", "svb", "lvb", "vmin", "vmax",
        ] {
            assert!(
                sizing.contains(&format!("`{unit}`")),
                "sizing guide missing rejected unit `{unit}`"
            );
        }
        assert!(sizing.contains(&DEFAULT_VIEWPORT_WIDTH_PX.to_string()));
        assert!(sizing.contains(&MIN_VIEWPORT_WIDTH_PX.to_string()));
        assert!(sizing.contains("1,600") || sizing.contains(&MAX_VIEWPORT_WIDTH_PX.to_string()));
        assert!(sizing.contains("4,000") || sizing.contains(&MAX_CAPTURE_HEIGHT_PX.to_string()));

        // Isolation topic documents sandbox, CSP, and window.shaman.
        let isolation = content_of("isolation");
        for required in [
            "sandbox allow-scripts",
            "connect-src 'none'",
            "window.shaman.isPreview",
            "window.shaman.appearance",
            "window.shaman.ready()",
            "localStorage",
        ] {
            assert!(
                isolation.contains(required),
                "isolation guide missing `{required}`"
            );
        }

        // Preview topic matches visual_preview size, viewport caps, and readiness wire values.
        let preview = content_of("preview");
        assert!(preview.contains(&format!("{} KiB", MAX_INLINE_HTML_BYTES / 1024)));
        assert!(preview.contains(&format!("{} MiB", MAX_HTML_FILE_BYTES / (1024 * 1024))));
        assert!(preview.contains(&format!("{} MiB", MAX_EMBEDDED_IMAGE_BYTES / (1024 * 1024))));
        assert!(preview.contains(&MAX_PREVIEW_VIEWPORTS.to_string()));
        assert!(preview.contains("25 MiB"));
        assert!(preview.contains("20 seconds"));
        assert!(preview.contains("explicit_ready"));

        // Publish topic documents publish_visual, shaman-visual://, and export_visual.
        let publish = content_of("publish");
        for required in [
            "publish_visual",
            "shaman-visual://",
            "export_visual",
            "prepared_path",
            "download_path",
            "160",
            "2,000",
        ] {
            assert!(
                publish.contains(required),
                "publish guide missing `{required}`"
            );
        }
    }

    #[test]
    fn mermaid_topic_covers_portable_subset_limits_and_fallback_without_worked_examples() {
        let ready = ready_bundled();
        let topic = ready
            .topics
            .iter()
            .find(|topic| topic.spec.id == "mermaid")
            .expect("mermaid topic registered");
        assert!(!topic.spec.requires_html_authoring);
        assert!(topic.matches("mermaid"));
        assert!(topic.matches("MERMAID"));
        assert!(topic.matches("diagrams"));
        for required in [
            "prose or Markdown tables",
            "honour explicit user preferences",
            "flowchart TD",
            "sequenceDiagram",
            "stateDiagram-v2",
            "classDiagram",
            "400 items",
            "8 nesting levels",
            "64 KiB",
            "mmdflux",
            "Rune",
            "MermaidKit",
            "source",
        ] {
            assert!(
                topic.content.contains(required),
                "mermaid guide must cover {required:?}"
            );
        }
        assert!(
            !topic.content.contains("```mermaid"),
            "built-in guide omits worked example fences per #1211"
        );
    }
}
