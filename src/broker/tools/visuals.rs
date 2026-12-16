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
    BrokerTool, BrokerTools, ProgressReporter, ToolAnswer, ToolCall, ToolImage, ToolProgress,
    ToolRefusal, takes_only,
};
use crate::{
    preview_browser::InstallProgress,
    protocol::{
        MAX_PUBLISHED_VISUAL_BYTES, MAX_VISUAL_DESCRIPTION_CHARS, MAX_VISUAL_TITLE_CHARS,
        MIN_VISUAL_DESCRIPTION_CHARS, PreviewId,
    },
    visual_preview::{
        DEFAULT_VIEWPORT_WIDTH_PX, MAX_CAPTURE_HEIGHT_PX, MAX_EMBEDDED_IMAGE_BYTES,
        MAX_HTML_FILE_BYTES, MAX_INLINE_HTML_BYTES, MAX_VIEWPORT_WIDTH_PX, MIN_VIEWPORT_WIDTH_PX,
        PreviewFileScope, PreviewInput, VIEWPORT_HEIGHT_UNITS_DISPLAY, compact_file_basename,
        format_compact_bytes, truncate_chars,
    },
};

pub(super) const DESCRIPTION: &str = "\
Render an inline HTML document or a permitted HTML file privately on the owning server inside an \
isolated, sandboxed headless browser and return a session-scoped preview_id, a PNG screenshot \
content block, measured dimensions, and bounded diagnostics. Pass exactly one of \"html\" (inline \
UTF-8 HTML string, up to 512 KiB) or \"file_path\" (absolute path to an .html or .htm file on the \
owning server within this session's permitted scope, up to 2 MiB), plus optional \"viewport_width\" \
(integer 240-1600 CSS pixels, default 760, the desktop transcript width). Permitted local PNG, \
JPEG, GIF, and WebP images within the session's scope (up to 10 MiB each; 25 MiB complete document \
excluding bundled libraries) are captured at preview time so the visual remains independent of \
later file edits or deletions. Arbitrary local references and unapproved external scripts or styles \
are rejected; when scope cannot be established, pass inline HTML with inline assets. The preview \
runs offline with network, filesystem, host APIs, credentials, navigation, and Broker access \
denied; viewport-height sizing units (vh, dvh, svh, lvh, vb, dvb, svb, lvb, vmin, vmax) are \
rejected to prevent resize feedback loops. Screenshots are capped at 4,000 px high (setting \
\"truncated\": true when content is taller). Unpublished previews remain private to your session \
and are discarded when your turn settles. If the preview browser is unavailable, use Mermaid \
diagrams or ordinary Markdown instead.";

pub(super) fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "html": {
                "type": "string",
                "description": format!(
                    "Self-contained inline HTML document to render in isolation (UTF-8, up to {} KiB). \
                     Provide either `html` or `file_path`, never both. Must not depend on external \
                     scripts/styles, arbitrary local files, or viewport-height sizing units \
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
                    "Viewport width in CSS pixels ({MIN_VIEWPORT_WIDTH_PX} to \
                     {MAX_VIEWPORT_WIDTH_PX}; defaults to {DEFAULT_VIEWPORT_WIDTH_PX}, the \
                     desktop transcript width). Capture height is capped at \
                     {MAX_CAPTURE_HEIGHT_PX} px."
                ),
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

impl BrokerTools {
    /// Answers `preview_visual`: renders isolated inline HTML or a permitted
    /// HTML file (with captured local images) on the owning Server, stores the
    /// private session-scoped preview, and returns compact structured
    /// diagnostics alongside an actual PNG image content block.
    pub(super) async fn preview_visual(&self, call: ToolCall) -> Result<ToolAnswer, ToolRefusal> {
        let tool = BrokerTool::PreviewVisual;
        takes_only(
            tool,
            &call.arguments,
            &["html", "file_path", "viewport_width"],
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

        let viewport_width = match call.arguments.get("viewport_width") {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) => match number.as_u64() {
                Some(width) => {
                    let width = u32::try_from(width).map_err(|_| {
                        ToolRefusal::new(format!(
                            "preview_visual's `viewport_width` must be between \
                             {MIN_VIEWPORT_WIDTH_PX} and {MAX_VIEWPORT_WIDTH_PX} CSS pixels."
                        ))
                    })?;
                    Some(width)
                }
                None => {
                    return Err(ToolRefusal::new(format!(
                        "preview_visual's `viewport_width` must be a whole number of CSS pixels \
                         between {MIN_VIEWPORT_WIDTH_PX} and {MAX_VIEWPORT_WIDTH_PX}."
                    )));
                }
            },
            Some(_) => {
                return Err(ToolRefusal::new(format!(
                    "preview_visual's `viewport_width` must be an integer between \
                     {MIN_VIEWPORT_WIDTH_PX} and {MAX_VIEWPORT_WIDTH_PX}."
                )));
            }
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
        let (scope, scope_unavailable_reason) =
            tokio::task::spawn_blocking(move || match session {
                Some(session) => match PreviewFileScope::from_session(&session) {
                    Ok(scope) => (Some(scope), None),
                    Err(reason) => (None, Some(reason)),
                },
                None => (
                    None,
                    Some("the calling session could not be found on this server".to_owned()),
                ),
            })
            .await
            .unwrap_or_else(|error| {
                (
                    None,
                    Some(format!("failed to inspect session scope: {error}")),
                )
            });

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
                input,
                scope,
                scope_unavailable_reason,
                viewport_width,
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
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(&outcome.png);
        Ok(ToolAnswer::with_images(
            structured,
            vec![ToolImage {
                base64_data: png_base64,
                mime_type: "image/png",
            }],
        ))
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
    }
}
