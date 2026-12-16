//! `preview_visual`: the Broker Tool through which an Agent asks the owning
//! Server to render a self-contained inline HTML document in strict isolation
//! and return a session-scoped preview ID, an actual PNG content block, and
//! compact bounded diagnostics.

use base64::Engine as _;
use serde_json::{Map, Value, json};

use super::{BrokerTool, BrokerTools, ToolAnswer, ToolCall, ToolImage, ToolRefusal, takes_only};
use crate::visual_preview::{
    DEFAULT_VIEWPORT_WIDTH_PX, MAX_CAPTURE_HEIGHT_PX, MAX_INLINE_HTML_BYTES, MAX_VIEWPORT_WIDTH_PX,
    MIN_VIEWPORT_WIDTH_PX, VIEWPORT_HEIGHT_UNITS_DISPLAY, format_compact_bytes,
};

pub(super) const DESCRIPTION: &str = "\
Render a self-contained inline HTML document privately on the owning server inside an isolated, \
sandboxed headless browser and return a session-scoped preview_id, a PNG screenshot content block, \
measured dimensions, and bounded diagnostics. Takes \"html\" (required string, up to 512 KiB) and \
optional \"viewport_width\" (integer 240-1600 CSS pixels, default 760, the desktop transcript \
width). The preview runs offline with network, filesystem, host APIs, credentials, navigation, and \
Broker access denied; viewport-height sizing units (vh, dvh, svh, lvh, vb, dvb, svb, lvb, vmin, \
vmax) are rejected to prevent resize feedback loops. Screenshots are capped at 4,000 px high \
(setting \"truncated\": true when content is taller). Unpublished previews remain private to your \
session and are discarded when your turn settles. If the preview browser is unavailable, use \
Mermaid diagrams or ordinary Markdown instead.";

pub(super) fn input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "html": {
                "type": "string",
                "description": format!(
                    "Self-contained inline HTML document to render in isolation (UTF-8, up to {} KiB). \
                     Must not depend on external network/CDN/file URLs or viewport-height sizing \
                     units ({VIEWPORT_HEIGHT_UNITS_DISPLAY}).",
                    MAX_INLINE_HTML_BYTES / 1024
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
        "required": ["html"],
        "additionalProperties": false,
    })
}

/// What a Transcript keeps of `preview_visual`'s arguments: compact metadata
/// alone, never raw HTML bytes.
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
        Some(_) => {
            kept.insert("html".to_owned(), Value::String("withheld".to_owned()));
        }
        None => {}
    }
    if let Some(width) = obj.get("viewport_width").and_then(Value::as_u64) {
        kept.insert("viewport_width".to_owned(), json!(width));
    }
    Value::Object(kept)
}

impl BrokerTools {
    /// Answers `preview_visual`: renders isolated inline HTML on the owning
    /// Server, stores the private session-scoped preview, and returns compact
    /// structured diagnostics alongside an actual PNG image content block.
    pub(super) async fn preview_visual(&self, call: ToolCall) -> Result<ToolAnswer, ToolRefusal> {
        let tool = BrokerTool::PreviewVisual;
        takes_only(tool, &call.arguments, &["html", "viewport_width"])?;

        let html = match call.arguments.get("html") {
            None | Some(Value::Null) => {
                return Err(ToolRefusal::new(
                    "preview_visual needs `html`, a self-contained inline HTML string.",
                ));
            }
            Some(Value::String(html)) => html.clone(),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "preview_visual's `html` must be a string.",
                ));
            }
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
        let sessions = self.sessions.clone();
        let outcome = service
            .preview_inline_checked(session_id, turn_id, html, viewport_width, move || {
                sessions.preview_still_live(session_id, turn_id)
            })
            .await
            .map_err(|error| ToolRefusal::new(error.to_string()))?;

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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded_preview_arguments_never_retain_raw_html() {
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
    }
}
