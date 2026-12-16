//! SVG and PNG export plus safe filename derivation for desktop Mermaid diagrams (issue #1215).
//!
//! SVG export serializes Rune's laid-out Mermaid vector drawing into a self-contained static SVG
//! document (`rune_kit::mermaid::try_drawing` + `Drawing::to_svg`). PNG export rasterizes the same
//! framed Mermaid drawing through an isolated offscreen Rune CPU runtime (`capture_subtree_pixels`)
//! at up to 2× scale so exported labels and shapes match what the desktop window draws with no
//! external browser or network dependency.

use std::cell::RefCell;

use rune::{ClipboardImage, El, Env, Runtime, el};
use rune_kit::MarkdownStyle;
use rune_kit::mermaid::MermaidError;

use super::{DiagramMeta, short_reason};

/// Generous layout width (points) for exported SVG and PNG diagrams so wide flowcharts and
/// sequence diagrams keep their natural aspect rather than squeezing into a narrow column.
pub(crate) const EXPORT_MAX_WIDTH: f32 = 1280.0;

/// Card padding (points) around the laid-out Mermaid drawing, matching `rune_mermaid`'s framed SVG.
pub(crate) const EXPORT_CARD_PAD: f32 = 16.0;

/// Card corner radius (points), matching `rune_mermaid`'s framed SVG.
pub(crate) const EXPORT_CARD_RADIUS: f32 = 6.0;

/// Target device scale for crisp HiDPI PNG export (clamped so neither side exceeds
/// [`EXPORT_MAX_PNG_SIDE`]).
const EXPORT_PNG_SCALE: f32 = 2.0;

/// Maximum PNG pixel dimension on either axis, keeping exports within clipboard and memory caps.
const EXPORT_MAX_PNG_SIDE: f32 = 4096.0;

/// Maximum stem length for derived export filenames.
const MAX_STEM_LEN: usize = 64;

/// Derives a cross-platform safe filename (without directory separators or reserved Windows device
/// names) from `meta`'s title when present, falling back to its diagram kind and finally `"diagram"`.
pub(crate) fn suggested_filename(meta: &DiagramMeta, extension: &str) -> String {
    let raw = meta
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(meta.kind);

    let mut stem = String::with_capacity(raw.len().min(MAX_STEM_LEN));
    let mut prev_sep = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if stem.len() >= MAX_STEM_LEN {
                break;
            }
            stem.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep && stem.len() < MAX_STEM_LEN {
            stem.push('-');
            prev_sep = true;
        }
    }
    while stem.ends_with('-') {
        stem.pop();
    }

    let stem = if stem.is_empty() || is_windows_reserved_stem(&stem) {
        "diagram".to_owned()
    } else {
        stem
    };
    let ext = extension.trim_start_matches('.');
    format!("{stem}.{ext}")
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

/// Renders `source` in `style` as a self-contained static framed-card SVG document.
pub(crate) fn render_svg(source: &str, style: &MarkdownStyle) -> Result<String, MermaidError> {
    let drawing = rune_kit::mermaid::try_drawing(source, style, EXPORT_MAX_WIDTH)?;
    Ok(drawing.to_svg())
}

/// Renders `source` in `style` as straight-alpha 8-bit sRGB PNG bytes at up to 2× scale using
/// Rune's CPU subtree rasterizer.
pub(crate) fn render_png(
    source: &str,
    style: &MarkdownStyle,
    dark: bool,
) -> Result<Vec<u8>, String> {
    let drawing = rune_kit::mermaid::try_drawing(source, style, EXPORT_MAX_WIDTH)
        .map_err(|err| short_reason(&err))?;

    let content_w = drawing.size[0].max(1.0);
    let content_h = drawing.size[1].max(1.0);
    let card_w = (content_w + 2.0 * EXPORT_CARD_PAD).ceil().max(1.0);
    let card_h = (content_h + 2.0 * EXPORT_CARD_PAD).ceil().max(1.0);

    let scale = EXPORT_PNG_SCALE
        .min(EXPORT_MAX_PNG_SIDE / card_w)
        .min(EXPORT_MAX_PNG_SIDE / card_h)
        .max(1.0);

    let card = el()
        .key("export-card")
        .w(card_w)
        .h(card_h)
        .padding(EXPORT_CARD_PAD)
        .radius(EXPORT_CARD_RADIUS)
        .fill(drawing.surface)
        .border(0.5, drawing.surface_border)
        .border_layout()
        .child(drawing.el.size(content_w, content_h));

    let state = RefCell::new(Some(card));
    let mut rt = Runtime::new(
        state,
        |slot: &RefCell<Option<El>>, _| {
            el().w_full()
                .h_full()
                .child(slot.borrow_mut().take().unwrap_or_else(el))
        },
        (card_w + 16.0, card_h + 16.0),
        Env::new(dark, scale),
    );
    rt.frame(0.0);

    let pixels = rt
        .capture_subtree_pixels("export-card")
        .map_err(|err| format!("Could not capture diagram image: {err}"))?;
    let image = pixels
        .with_rgba(ClipboardImage::from_rgba)
        .flatten()
        .ok_or_else(|| "Could not encode diagram PNG".to_owned())?;
    Ok(image.png().to_vec())
}
