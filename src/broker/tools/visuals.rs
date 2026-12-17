//! `preview_visual`: the Broker Tool through which an Agent asks the owning
//! Server to render an inline HTML document or permitted HTML file (with
//! embedded local PNG, JPEG, GIF, or WebP images) in strict isolation and
//! return a session-scoped preview ID, an actual PNG content block, and
//! compact bounded diagnostics.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;

use super::{
    BrokerTool, BrokerTools, ProgressReporter, ToolAnswer, ToolCall, ToolContent, ToolProgress,
    ToolRefusal, takes_only,
};
use crate::{
    preview_browser::InstallProgress,
    protocol::{
        MAX_PUBLISHED_VISUAL_BYTES, MAX_VISUAL_DESCRIPTION_CHARS, MAX_VISUAL_TITLE_CHARS,
        MIN_VISUAL_DESCRIPTION_CHARS, PreviewAppearance, PreviewId, VisualId,
    },
    visual_preview::{
        DEFAULT_VIEWPORT_WIDTH_PX, MAX_CAPTURE_HEIGHT_PX, MAX_EMBEDDED_IMAGE_BYTES,
        MAX_HTML_FILE_BYTES, MAX_INLINE_HTML_BYTES, MAX_PREVIEW_VIEWPORTS,
        MAX_VIEWPORT_LABEL_CHARS, MAX_VIEWPORT_WIDTH_PX, MIN_VIEWPORT_WIDTH_PX, PreviewFileScope,
        PreviewInput, PreviewParams, PreviewScreenshotDelivery, PreviewViewportInput,
        VIEWPORT_HEIGHT_UNITS_DISPLAY, compact_file_basename, format_compact_bytes, truncate_chars,
    },
};

pub(super) const DESCRIPTION: &str = "\
Render an inline HTML document or a permitted HTML file privately on the owning server inside an \
isolated, sandboxed headless browser and return one session-scoped preview_id, labelled PNG \
screenshot content blocks, measured dimensions, readiness metadata, and bounded diagnostics per \
viewport. Pass exactly one of \"html\" (inline UTF-8 HTML string, up to 512 KiB) or \"file_path\" \
(absolute path to an .html or .htm file on the owning server within this session's permitted \
scope, up to 2 MiB). Defaults to one desktop transcript viewport (760 CSS pixels, light \
appearance). Optionally pass \"viewport_width\" (integer 240-1600 CSS pixels) and/or \
\"appearance\" (\"light\" or \"dark\") for a single viewport, OR pass \"viewports\" (1 to 6 \
objects with \"width\" 240-1600, optional \"appearance\" \"light\"/\"dark\", and optional \
\"label\") to inspect responsive layouts and light/dark appearances in one preview. The first included \
viewport supplies the still preview if you publish the returned preview_id with publish_visual. \
Permitted local PNG, JPEG, GIF, and WebP images within the session's scope (up to 10 MiB each; \
25 MiB complete document excluding bundled libraries) are captured at preview time so the visual \
remains independent of later file edits or deletions. Bundled server libraries may be referenced \
offline without network access: classic scripts (`chart.js`, `motion`, `d3`, `lucide`, `katex` via \
`<script src=\"shaman-lib://<id>\">` or `libs/<id>/<asset>`), ES modules (`three`, \
`libs/three/addons/controls/OrbitControls.js`, `libs/katex/katex.mjs`, \
`libs/katex/contrib/auto-render.mjs` via `<script type=\"module\">` or `<script type=\"importmap\">`, \
e.g. `import * as THREE from 'shaman-lib://three'`), and stylesheets (`libs/katex/katex.min.css` \
via `<link rel=\"stylesheet\">`); only requested library resources (and declared companion \
modules/fonts) are resolved locally and they stay outside the 25 MiB authored document allowance. \
Headless previews may lack WebGL, so Three.js visuals should check WebGL availability (or wrap \
`new THREE.WebGLRenderer(...)` in `try/catch`) and render a graceful fallback (such as a 2D canvas \
projection or SVG/HTML view) when WebGL is unavailable. Arbitrary local references, unknown or \
unverified dependencies, and unapproved external scripts or styles are rejected without network \
fallback; when scope cannot be established, pass inline HTML with inline assets or bundled \
libraries. Readiness is \
detected automatically within a bounded deadline; pages may inspect \
`window.shaman.isPreview` (`true`) and `window.shaman.appearance` (`\"light\"` or `\"dark\"`) and \
optionally call `window.shaman.ready()` once a meaningful frame is drawn. Continuously animated \
pages settle cleanly into a useful still, and Chart.js entrance animations are suppressed \
automatically when present. The preview runs offline with network, filesystem, host APIs, \
credentials, navigation, and Broker access denied; viewport-height sizing units (vh, dvh, svh, \
lvh, vb, dvb, svb, lvb, vmin, vmax) are rejected to prevent resize feedback loops. Screenshots \
are capped at 4,000 px high (setting \"truncated\": true when content is taller), and provider \
payload limits are enforced explicitly (omitted screenshots are always flagged in diagnostics and \
labels, never silently truncated). Unpublished previews remain private to your session and are \
discarded when your turn settles. Call `read_visual_guide` for focused authoring topics \
(design, interaction, animation, theme variables, sizing, isolation, preview, publish, and \
per-library references). If the preview browser is unavailable, use Mermaid diagrams or \
ordinary Markdown instead.";

pub(super) fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "html": {
                "type": "string",
                "description": format!(
                    "Self-contained inline HTML document to render in isolation (UTF-8, up to {} KiB). \
                     Provide either `html` or `file_path`, never both. May reference bundled server \
                     libraries offline: classic scripts (`chart.js`, `motion`, `d3`, `lucide`, \
                     `katex` via `<script src>`), ES modules (`three`, `OrbitControls`, `katex.mjs`, \
                     `auto-render.mjs` via `<script type=\"module\">` / `<script type=\"importmap\">`), \
                     and stylesheets (`libs/katex/katex.min.css`). Three.js visuals should fall back \
                     gracefully when WebGL is unavailable in headless previews. Must not depend on \
                     unapproved external scripts/styles, unknown or unverified dependencies, \
                     arbitrary local files, or viewport-height sizing units \
                     ({VIEWPORT_HEIGHT_UNITS_DISPLAY}).",
                    MAX_INLINE_HTML_BYTES / 1024
                ),
            },
            "file_path": {
                "type": "string",
                "description": format!(
                    "Absolute path to an .html or .htm file on the owning server within this \
                     session's permitted scope (UTF-8, up to {} MiB). Provide either `file_path` \
                     or `html`, never both. Permitted local PNG, JPEG, GIF, and WebP images within \
                     scope (up to {} MiB each; {} MiB complete document excluding bundled libraries) \
                     are captured during preview.",
                    MAX_HTML_FILE_BYTES / (1024 * 1024),
                    MAX_EMBEDDED_IMAGE_BYTES / (1024 * 1024),
                    MAX_PUBLISHED_VISUAL_BYTES / (1024 * 1024)
                ),
            },
            "viewport_width": {
                "type": "integer",
                "minimum": MIN_VIEWPORT_WIDTH_PX,
                "maximum": MAX_VIEWPORT_WIDTH_PX,
                "description": format!(
                    "Single viewport width in CSS pixels ({MIN_VIEWPORT_WIDTH_PX} to \
                     {MAX_VIEWPORT_WIDTH_PX}; defaults to {DEFAULT_VIEWPORT_WIDTH_PX}, the \
                     desktop transcript width). Cannot be combined with `viewports`. Capture \
                     height is capped at {MAX_CAPTURE_HEIGHT_PX} px."
                ),
            },
            "appearance": {
                "type": "string",
                "enum": ["light", "dark"],
                "description": "Default colour-scheme appearance override (\"light\" or \"dark\"; defaults to \"light\") emulated via `prefers-color-scheme` and exposed on `window.shaman.appearance`.",
            },
            "viewports": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_PREVIEW_VIEWPORTS,
                "description": format!(
                    "Multiple viewports (1 to {MAX_PREVIEW_VIEWPORTS}) to render and diagnose in \
                     one preview call under a single preview_id. Cannot be combined with \
                     `viewport_width`. The first included viewport provides the primary still \
                     when published."
                ),
                "items": {
                    "type": "object",
                    "properties": {
                        "width": {
                            "type": "integer",
                            "minimum": MIN_VIEWPORT_WIDTH_PX,
                            "maximum": MAX_VIEWPORT_WIDTH_PX,
                            "description": format!(
                                "Viewport width in CSS pixels ({MIN_VIEWPORT_WIDTH_PX} to {MAX_VIEWPORT_WIDTH_PX})."
                            ),
                        },
                        "appearance": {
                            "type": "string",
                            "enum": ["light", "dark"],
                            "description": "Colour-scheme override for this viewport (defaults to top-level `appearance` or \"light\").",
                        },
                        "label": {
                            "type": "string",
                            "maxLength": MAX_VIEWPORT_LABEL_CHARS,
                            "description": format!(
                                "Optional short human-readable label (e.g. \"desktop-light\", \"phone-dark\", up to {MAX_VIEWPORT_LABEL_CHARS} chars); auto-generated when omitted."
                            ),
                        },
                    },
                    "required": ["width"],
                    "additionalProperties": false,
                },
            },
        },
        "additionalProperties": false,
    })
}

/// What a Transcript keeps of `preview_visual`'s arguments: compact metadata
/// alone, never raw HTML bytes or full host filesystem paths.
pub(super) fn recorded_preview_arguments(arguments: &Value) -> Value {
    let Some(obj) = arguments.as_object() else {
        return json!({ "html": "withheld" });
    };
    let mut kept = Map::new();
    match obj.get("html") {
        Some(Value::String(html)) => {
            kept.insert(
                "html".to_owned(),
                Value::String(format!(
                    "inline HTML ({})",
                    format_compact_bytes(html.len())
                )),
            );
        }
        Some(Value::Null) | None => {}
        Some(_) => {
            kept.insert("html".to_owned(), Value::String("withheld".to_owned()));
        }
    }
    match obj.get("file_path") {
        Some(Value::String(path)) => {
            let summary = match compact_file_basename(path) {
                Some(name) => format!("HTML file ({name})"),
                None => "HTML file".to_owned(),
            };
            kept.insert("file_path".to_owned(), Value::String(summary));
        }
        Some(Value::Null) | None => {}
        Some(_) => {
            kept.insert("file_path".to_owned(), Value::String("withheld".to_owned()));
        }
    }
    if let Some(width) = obj.get("viewport_width").and_then(Value::as_u64) {
        kept.insert("viewport_width".to_owned(), json!(width));
    }
    if let Some(raw_app) = obj.get("appearance").and_then(Value::as_str)
        && let Some(appearance) = PreviewAppearance::parse(raw_app)
    {
        kept.insert(
            "appearance".to_owned(),
            Value::String(appearance.as_str().to_owned()),
        );
    }
    if let Some(Value::Array(items)) = obj.get("viewports")
        && !items.is_empty()
    {
        let mut summaries = Vec::new();
        for item in items.iter().take(MAX_PREVIEW_VIEWPORTS) {
            if let Some(vp) = item.as_object()
                && let Some(width) = vp.get("width").and_then(Value::as_u64)
            {
                let app = vp
                    .get("appearance")
                    .and_then(Value::as_str)
                    .and_then(PreviewAppearance::parse)
                    .map_or("light", PreviewAppearance::as_str);
                summaries.push(format!("{width}px {app}"));
            }
        }
        if !summaries.is_empty() {
            let extra = items.len().saturating_sub(summaries.len());
            let suffix = if extra > 0 {
                format!(", +{extra} more")
            } else {
                String::new()
            };
            kept.insert(
                "viewports".to_owned(),
                Value::String(format!(
                    "{} ({}{suffix})",
                    items.len(),
                    summaries.join(", ")
                )),
            );
        }
    }
    Value::Object(kept)
}

pub(super) const PUBLISH_DESCRIPTION: &str = "\
Commit a checked preview from `preview_visual` as an immutable session-owned visual and return a \
fresh `visual_id` and labelled Markdown reference (`[Title](shaman-visual://<visual_id>)`) to \
place in your message. Takes \"preview_id\" (required string returned by a successful \
`preview_visual` call in this session and turn), \"title\" (required short title, up to 160 \
characters), and \"description\" (required meaningful plain-text alternative describing what the \
visual shows and its key takeaways, distinct from `title`, up to 2,000 characters). Saves the \
exact previewed document, captured assets, measurements, and still preview before returning. \
Revisions require a new `preview_visual` call and receive a fresh `visual_id`, leaving earlier \
publications intact.";

pub(super) fn publish_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "preview_id": {
                "type": "string",
                "description": "Session-scoped preview_id returned by a successful preview_visual call in the current turn.",
            },
            "title": {
                "type": "string",
                "description": format!(
                    "Short human-readable title for the published visual (up to {MAX_VISUAL_TITLE_CHARS} characters)."
                ),
            },
            "description": {
                "type": "string",
                "description": format!(
                    "Meaningful plain-text description (text alternative) explaining what the \
                     visual shows and its key takeaways for screen readers, text-only terminals, \
                     and fallback views (at least {MIN_VISUAL_DESCRIPTION_CHARS} characters, \
                     multiple words, distinct from title, up to {MAX_VISUAL_DESCRIPTION_CHARS} \
                     characters)."
                ),
            },
        },
        "required": ["preview_id", "title", "description"],
        "additionalProperties": false,
    })
}

/// What a Transcript keeps of `publish_visual`'s arguments: compact metadata
/// alone, bounding any overly long text.
pub(super) fn recorded_publish_arguments(arguments: &Value) -> Value {
    let Some(obj) = arguments.as_object() else {
        return json!({});
    };
    let mut kept = Map::new();
    if let Some(Value::String(preview_id)) = obj.get("preview_id") {
        let (compact, _) = truncate_chars(preview_id.trim(), 80);
        kept.insert("preview_id".to_owned(), Value::String(compact));
    }
    if let Some(Value::String(title)) = obj.get("title") {
        let collapsed = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let (compact, _) = truncate_chars(&collapsed, MAX_VISUAL_TITLE_CHARS);
        kept.insert("title".to_owned(), Value::String(compact));
    }
    if let Some(Value::String(description)) = obj.get("description") {
        let collapsed = description.split_whitespace().collect::<Vec<_>>().join(" ");
        let (compact, _) = truncate_chars(&collapsed, 160);
        kept.insert("description".to_owned(), Value::String(compact));
    }
    Value::Object(kept)
}

pub(super) const EXPORT_DESCRIPTION: &str = "\
Prepare a single self-contained, offline standalone HTML file for a published visual owned by this \
session inside Shaman-managed storage on the owning server, at the user's request. Takes only \
\"visual_id\" (required string returned by a prior `publish_visual` call in this session). \
Returns `prepared_path` (the file inside Shaman-managed storage), `download_path` (an \
authenticated reader-accessible download reference over the existing connection), \
`suggested_filename`, `visual_uri`, and `byte_length`. The Broker never writes to an \
agent-chosen path; if the user asked to place the exported HTML in their project, copy from \
`prepared_path` using your provider's ordinary file tools under existing file permissions. \
Leaves the session unchanged and works even when visual authoring is disabled.";

pub(super) fn export_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "visual_id": {
                "type": "string",
                "description": "Session-owned visual_id returned by a prior publish_visual call in this session.",
            },
        },
        "required": ["visual_id"],
        "additionalProperties": false,
    })
}

/// What a Transcript keeps of `export_visual`'s arguments: compact metadata
/// alone.
pub(super) fn recorded_export_arguments(arguments: &Value) -> Value {
    let Some(obj) = arguments.as_object() else {
        return json!({});
    };
    let mut kept = Map::new();
    if let Some(Value::String(visual_id)) = obj.get("visual_id") {
        let (compact, _) = truncate_chars(visual_id.trim(), 80);
        kept.insert("visual_id".to_owned(), Value::String(compact));
    }
    Value::Object(kept)
}

impl BrokerTools {
    /// Answers `preview_visual`: renders isolated inline HTML or a permitted
    /// HTML file (with captured local images) across one or more viewports on
    /// the owning Server, stores the private session-scoped preview, and
    /// returns compact structured diagnostics alongside labelled PNG image
    /// content blocks.
    pub(super) async fn preview_visual(&self, call: ToolCall) -> Result<ToolAnswer, ToolRefusal> {
        let tool = BrokerTool::PreviewVisual;
        takes_only(
            tool,
            &call.arguments,
            &[
                "html",
                "file_path",
                "viewport_width",
                "appearance",
                "viewports",
            ],
        )?;

        let html = match call.arguments.get("html") {
            None | Some(Value::Null) => None,
            Some(Value::String(html)) => Some(html.clone()),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "preview_visual's `html` must be a string.",
                ));
            }
        };

        let file_path = match call.arguments.get("file_path") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) => Some(path.clone()),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "preview_visual's `file_path` must be a string.",
                ));
            }
        };

        let input = match (html, file_path) {
            (Some(_), Some(_)) => {
                return Err(ToolRefusal::new(
                    "preview_visual accepts either `html` or `file_path`, not both.",
                ));
            }
            (None, None) => {
                return Err(ToolRefusal::new(
                    "preview_visual needs exactly one of `html` (an inline HTML string) or \
                     `file_path` (an absolute HTML file path on the owning server).",
                ));
            }
            (Some(html), None) => PreviewInput::InlineHtml(html),
            (None, Some(path)) => PreviewInput::HtmlFile(PathBuf::from(path)),
        };

        let default_appearance = match call.arguments.get("appearance") {
            None | Some(Value::Null) => PreviewAppearance::Light,
            Some(Value::String(raw)) => PreviewAppearance::parse(raw).ok_or_else(|| {
                ToolRefusal::new(
                    "preview_visual's `appearance` must be \"light\" or \"dark\".".to_owned(),
                )
            })?,
            Some(_) => {
                return Err(ToolRefusal::new(
                    "preview_visual's `appearance` must be \"light\" or \"dark\".",
                ));
            }
        };

        let viewport_width = match call.arguments.get("viewport_width") {
            None | Some(Value::Null) => None,
            Some(value) => Some(parse_viewport_width(value, "`viewport_width`")?),
        };

        let raw_viewports = match call.arguments.get("viewports") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) => Some(items),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "preview_visual's `viewports` must be an array of viewport objects.",
                ));
            }
        };

        if viewport_width.is_some() && raw_viewports.is_some() {
            return Err(ToolRefusal::new(
                "preview_visual accepts either `viewports` or `viewport_width`, not both.",
            ));
        }

        let viewports = match (viewport_width, raw_viewports) {
            (Some(width), None) => vec![PreviewViewportInput {
                label: None,
                width,
                appearance: None,
            }],
            (None, Some(items)) => {
                if items.is_empty() {
                    return Err(ToolRefusal::new(
                        "preview_visual's `viewports` must contain at least one viewport.",
                    ));
                }
                let mut parsed = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let Some(obj) = item.as_object() else {
                        return Err(ToolRefusal::new(format!(
                            "preview_visual's `viewports[{idx}]` must be an object with `width`, \
                             optional `appearance`, and optional `label`."
                        )));
                    };
                    for key in obj.keys() {
                        if !matches!(key.as_str(), "width" | "appearance" | "label") {
                            return Err(ToolRefusal::new(format!(
                                "preview_visual's `viewports[{idx}]` does not accept `{key}` \
                                 (allowed keys: `width`, `appearance`, `label`)."
                            )));
                        }
                    }
                    let width_val = obj.get("width").ok_or_else(|| {
                        ToolRefusal::new(format!(
                            "preview_visual's `viewports[{idx}]` requires `width` \
                             ({MIN_VIEWPORT_WIDTH_PX} to {MAX_VIEWPORT_WIDTH_PX} CSS pixels)."
                        ))
                    })?;
                    let width =
                        parse_viewport_width(width_val, &format!("`viewports[{idx}].width`"))?;
                    let appearance = match obj.get("appearance") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(raw)) => {
                            Some(PreviewAppearance::parse(raw).ok_or_else(|| {
                                ToolRefusal::new(format!(
                                    "preview_visual's `viewports[{idx}].appearance` must be \
                                     \"light\" or \"dark\"."
                                ))
                            })?)
                        }
                        Some(_) => {
                            return Err(ToolRefusal::new(format!(
                                "preview_visual's `viewports[{idx}].appearance` must be \"light\" \
                                 or \"dark\"."
                            )));
                        }
                    };
                    let label = match obj.get("label") {
                        None | Some(Value::Null) => None,
                        Some(Value::String(raw)) => Some(raw.clone()),
                        Some(_) => {
                            return Err(ToolRefusal::new(format!(
                                "preview_visual's `viewports[{idx}].label` must be a string."
                            )));
                        }
                    };
                    parsed.push(PreviewViewportInput {
                        label,
                        width,
                        appearance,
                    });
                }
                parsed
            }
            (None, None) => Vec::new(),
            (Some(_), Some(_)) => unreachable!("checked above"),
        };

        let Some(service) = &self.visual_previews else {
            return Err(ToolRefusal::new(format!(
                "Visual preview service is unavailable on this server. {}",
                crate::preview_browser::FALLBACK_NOTE
            )));
        };

        let session_id = call.caller.session_id();
        let turn_id = self.sessions.active_turn_id(session_id);
        let session = self.sessions.session(session_id);
        let scope = tokio::task::spawn_blocking(move || match session {
            Some(session) => PreviewFileScope::from_session(&session),
            None => Err("the calling session could not be found on this server".to_owned()),
        })
        .await
        .unwrap_or_else(|error| Err(format!("failed to inspect session scope: {error}")));

        let sessions = self.sessions.clone();
        let progress_guard = self.sessions.begin_visual_preview_progress(session_id);
        let progress_interval = self.visual_preview_progress_interval;

        let (progress_tx, forwarder) = match call.progress {
            Some(reporter) => {
                let (tx, rx) = mpsc::unbounded_channel::<InstallProgress>();
                let handle = tokio::spawn(forward_mcp_install_progress(
                    rx,
                    reporter,
                    progress_interval,
                ));
                (Some(tx), Some(handle))
            }
            None => (None, None),
        };

        let mut throttle = ProgressThrottle::new();
        let outcome = service
            .preview_with_progress(
                session_id,
                turn_id,
                PreviewParams {
                    input,
                    scope,
                    viewports,
                    default_appearance,
                },
                move || sessions.preview_still_live(session_id, turn_id),
                |progress| {
                    if !throttle.should_emit(&progress) {
                        return;
                    }
                    if let Some(guard) = &progress_guard {
                        guard.set_progress(Some(progress.display_label()));
                    }
                    if let Some(tx) = &progress_tx {
                        let _ = tx.send(progress);
                    }
                },
            )
            .await;

        drop(progress_tx);
        if let Some(handle) = forwarder {
            let _ = handle.await;
        }
        drop(progress_guard);

        let outcome = outcome.map_err(|error| ToolRefusal::new(error.to_string()))?;

        let structured = serde_json::to_value(&outcome.diagnostics)
            .expect("preview visual diagnostics always serialize");
        let mut extras = Vec::with_capacity(outcome.deliveries.len() * 2);
        for delivery in outcome.deliveries {
            match delivery {
                PreviewScreenshotDelivery::Included { label_text, png } => {
                    extras.push(ToolContent::Text(label_text));
                    extras.push(ToolContent::Image {
                        base64_data: base64::engine::general_purpose::STANDARD.encode(&png),
                        mime_type: "image/png",
                    });
                }
                PreviewScreenshotDelivery::Omitted { label_text } => {
                    extras.push(ToolContent::Text(label_text));
                }
            }
        }
        Ok(ToolAnswer::with_extras(structured, extras))
    }

    /// Answers `publish_visual`: commits the exact previewed document, captured
    /// assets, measurements, and still preview to immutable session storage
    /// and returns a compact structured [`PublishVisualResult`].
    pub(super) async fn publish_visual(&self, call: ToolCall) -> Result<Value, ToolRefusal> {
        let tool = BrokerTool::PublishVisual;
        takes_only(
            tool,
            &call.arguments,
            &["preview_id", "title", "description"],
        )?;

        let raw_preview_id = match call.arguments.get("preview_id") {
            None | Some(Value::Null) => {
                return Err(ToolRefusal::new(
                    "publish_visual needs `preview_id`, returned by a successful `preview_visual` \
                     call in this session.",
                ));
            }
            Some(Value::String(id)) => id.as_str(),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "publish_visual's `preview_id` must be a string.",
                ));
            }
        };
        let Some(preview_id) = PreviewId::parse(raw_preview_id) else {
            return Err(ToolRefusal::new(
                "publish_visual's `preview_id` is not a valid preview identifier. Call \
                 `preview_visual` first and pass its returned `preview_id`.",
            ));
        };

        let title = match call.arguments.get("title") {
            None | Some(Value::Null) => {
                return Err(ToolRefusal::new(
                    "publish_visual needs `title`, a short human-readable title for the visual.",
                ));
            }
            Some(Value::String(title)) => title.as_str(),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "publish_visual's `title` must be a string.",
                ));
            }
        };

        let description = match call.arguments.get("description") {
            None | Some(Value::Null) => {
                return Err(ToolRefusal::new(
                    "publish_visual needs `description`, a meaningful plain-text description of \
                     what the visual shows.",
                ));
            }
            Some(Value::String(description)) => description.as_str(),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "publish_visual's `description` must be a string.",
                ));
            }
        };

        let Some(service) = &self.visual_previews else {
            return Err(ToolRefusal::new(
                "Visual publication service is unavailable on this server.",
            ));
        };

        let session_id = call.caller.session_id();
        let published = service
            .publish_preview(session_id, &preview_id, title, description, &self.sessions)
            .await
            .map_err(|error| ToolRefusal::new(error.to_string()))?;

        Ok(serde_json::to_value(&published).expect("publish visual result always serializes"))
    }

    /// Answers `export_visual`: packages one session-owned published visual
    /// into a single offline standalone HTML file inside Shaman-managed
    /// storage and returns its prepared path alongside the authenticated
    /// reader-accessible download reference. Never accepts an agent-chosen
    /// destination path.
    pub(super) async fn export_visual(&self, call: ToolCall) -> Result<Value, ToolRefusal> {
        let tool = BrokerTool::ExportVisual;
        takes_only(tool, &call.arguments, &["visual_id"])?;

        let raw_visual_id = match call.arguments.get("visual_id") {
            None | Some(Value::Null) => {
                return Err(ToolRefusal::new(
                    "export_visual needs `visual_id`, returned by a prior `publish_visual` call \
                     in this session.",
                ));
            }
            Some(Value::String(id)) => id.as_str(),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "export_visual's `visual_id` must be a string.",
                ));
            }
        };
        let Some(visual_id) = VisualId::parse(raw_visual_id) else {
            return Err(ToolRefusal::new(
                "export_visual's `visual_id` is not a valid visual identifier. Pass a `visual_id` \
                 returned by `publish_visual` in this session.",
            ));
        };

        let Some(service) = &self.visual_previews else {
            return Err(ToolRefusal::new(
                "Visual export service is unavailable on this server.",
            ));
        };

        let session_id = call.caller.session_id();
        let exported = service
            .export_visual(session_id, &visual_id)
            .await
            .map_err(|error| ToolRefusal::new(error.to_string()))?;

        Ok(serde_json::to_value(&exported).expect("export visual result always serializes"))
    }
}

fn parse_viewport_width(value: &Value, field_name: &str) -> Result<u32, ToolRefusal> {
    match value {
        Value::Number(number) => match number.as_u64() {
            Some(width) => u32::try_from(width).map_err(|_| {
                ToolRefusal::new(format!(
                    "preview_visual's {field_name} must be between {MIN_VIEWPORT_WIDTH_PX} and \
                     {MAX_VIEWPORT_WIDTH_PX} CSS pixels."
                ))
            }),
            None => Err(ToolRefusal::new(format!(
                "preview_visual's {field_name} must be a whole number of CSS pixels between \
                 {MIN_VIEWPORT_WIDTH_PX} and {MAX_VIEWPORT_WIDTH_PX}."
            ))),
        },
        _ => Err(ToolRefusal::new(format!(
            "preview_visual's {field_name} must be an integer between {MIN_VIEWPORT_WIDTH_PX} and \
             {MAX_VIEWPORT_WIDTH_PX}."
        ))),
    }
}

/// Coalesces high-frequency download chunk callbacks while guaranteeing that
/// every phase transition and terminal milestone (`Downloading` 0%/100%,
/// `Verifying`, `Extracting`, `Complete`) is emitted immediately.
struct ProgressThrottle {
    last_percent: Option<u64>,
    last_emitted_at: Option<Instant>,
}

impl ProgressThrottle {
    const MIN_BYTE_UPDATE_INTERVAL: Duration = Duration::from_millis(250);

    fn new() -> Self {
        Self {
            last_percent: None,
            last_emitted_at: None,
        }
    }

    fn should_emit(&mut self, progress: &InstallProgress) -> bool {
        let now = Instant::now();
        if progress.is_phase_milestone() {
            if let InstallProgress::Downloading {
                received_bytes,
                total_bytes,
            } = *progress
                && let Some(pct) = received_bytes
                    .min(total_bytes)
                    .saturating_mul(100)
                    .checked_div(total_bytes)
            {
                self.last_percent = Some(pct.min(100));
            }
            self.last_emitted_at = Some(now);
            return true;
        }
        let InstallProgress::Downloading {
            received_bytes,
            total_bytes,
        } = *progress
        else {
            self.last_emitted_at = Some(now);
            return true;
        };
        let pct = received_bytes
            .min(total_bytes)
            .saturating_mul(100)
            .checked_div(total_bytes)
            .unwrap_or(0)
            .min(100);
        let percent_advanced = self.last_percent != Some(pct);
        let interval_elapsed = self
            .last_emitted_at
            .is_none_or(|prev| now.duration_since(prev) >= Self::MIN_BYTE_UPDATE_INTERVAL);
        if percent_advanced || interval_elapsed {
            self.last_percent = Some(pct);
            self.last_emitted_at = Some(now);
            true
        } else {
            false
        }
    }
}

/// Streams actual preview browser installation progress over MCP
/// `notifications/progress` and emits periodic keepalive progress updates at
/// `heartbeat_every` so provider harnesses keep the call pending without
/// polling loops. Emits nothing if `rx` closes without any install progress
/// (the already-installed fast path).
async fn forward_mcp_install_progress(
    mut rx: mpsc::UnboundedReceiver<InstallProgress>,
    reporter: ProgressReporter,
    heartbeat_every: Duration,
) {
    let Some(first) = rx.recv().await else {
        return;
    };

    let every = heartbeat_every.max(Duration::from_millis(1));
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut sent_progress = 0.0_f64;
    let mut last_message = String::new();

    let emit = |target: f64, message: String, sent: &mut f64, last: &mut String| {
        let value = if *sent == 0.0 {
            target
        } else {
            target.max(*sent + 0.01)
        };
        *sent = value;
        *last = message.clone();
        reporter(ToolProgress {
            progress: value,
            total: value.max(100.0),
            message,
        })
    };

    emit(
        progress_fraction(&first),
        first.display_label(),
        &mut sent_progress,
        &mut last_message,
    )
    .await;

    loop {
        tokio::select! {
            biased;
            next = rx.recv() => {
                match next {
                    Some(progress) => {
                        emit(
                            progress_fraction(&progress),
                            progress.display_label(),
                            &mut sent_progress,
                            &mut last_message,
                        )
                        .await;
                        heartbeat.reset();
                    }
                    None => break,
                }
            }
            _ = heartbeat.tick() => {
                emit(
                    sent_progress + 0.01,
                    last_message.clone(),
                    &mut sent_progress,
                    &mut last_message,
                )
                .await;
            }
        }
    }
}

fn progress_fraction(progress: &InstallProgress) -> f64 {
    match *progress {
        InstallProgress::Preparing => 0.5,
        InstallProgress::Downloading {
            received_bytes,
            total_bytes,
        } => {
            if total_bytes > 0 {
                let ratio = (received_bytes.min(total_bytes) as f64) / (total_bytes as f64);
                (1.0 + ratio * 84.0).clamp(1.0, 85.0)
            } else {
                1.0
            }
        }
        InstallProgress::Verifying => 90.0,
        InstallProgress::Extracting => 95.0,
        InstallProgress::Complete => 100.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_preview_arguments_never_retain_raw_html_or_full_file_paths() {
        let secret_html = "<!doctype html><h1>RAW_SECRET_PAYLOAD_DO_NOT_RECORD</h1>";
        let args = json!({
            "html": secret_html,
            "viewport_width": 640,
        });
        let recorded = recorded_preview_arguments(&args);
        let serialized = recorded.to_string();
        assert!(
            !serialized.contains("RAW_SECRET_PAYLOAD_DO_NOT_RECORD"),
            "raw HTML must not appear in recorded arguments: {serialized}"
        );
        assert_eq!(recorded["viewport_width"], json!(640));
        assert!(
            recorded["html"]
                .as_str()
                .is_some_and(|s| s.starts_with("inline HTML (")),
            "{recorded}"
        );

        for full_path in [
            r"C:\Users\secret-owner\private-project\charts\dashboard.html",
            "/home/secret-owner/private-project/charts/dashboard.html",
        ] {
            let file_args = json!({
                "file_path": full_path,
                "viewport_width": 900,
            });
            let file_recorded = recorded_preview_arguments(&file_args);
            let file_serialized = file_recorded.to_string();
            assert!(
                !file_serialized.contains("secret-owner")
                    && !file_serialized.contains("private-project"),
                "full host path must not appear in recorded arguments: {file_serialized}"
            );
            assert_eq!(
                file_recorded["file_path"],
                json!("HTML file (dashboard.html)")
            );
            assert_eq!(file_recorded["viewport_width"], json!(900));
        }

        let multi_args = json!({
            "html": secret_html,
            "viewports": [
                { "width": 760, "appearance": "light", "label": "desktop" },
                { "width": 390, "appearance": "dark", "label": "phone" },
            ],
        });
        let multi_recorded = recorded_preview_arguments(&multi_args);
        assert!(
            !multi_recorded
                .to_string()
                .contains("RAW_SECRET_PAYLOAD_DO_NOT_RECORD")
        );
        assert_eq!(
            multi_recorded["viewports"],
            json!("2 (760px light, 390px dark)")
        );
    }
}
