//! Desktop tests for Mermaid diagram expansion, pan/zoom/fit/reset, focus restoration,
//! toolbar/context-menu/keyboard equivalents, copy semantics, accessibility, and independent
//! parsing/verification of exported SVG and PNG files (issue #1215).

use std::io::Cursor;
use std::path::PathBuf;

use rune::{Key, Mods, PopupEntry, Runtime, WheelEvent};
use rune_kit::zoom_pan::ZoomPanView;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::keys::KeySurface;
use shaman_client_runtime::{Ask, RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    EffectiveSettings, MessageId, MessageRole, MessageStatus, SessionReference, SessionSnapshot,
    TextSelectionPlainText, TurnStatus,
};

use super::export::{render_png, render_svg, suggested_filename};
use super::viewer::{
    VIEWER_CANVAS_KEY, VIEWER_CLOSE_KEY, VIEWER_COPY_IMAGE_KEY, VIEWER_COPY_SOURCE_KEY,
    VIEWER_FIGURE_KEY, VIEWER_FIT_KEY, VIEWER_KEY, VIEWER_RESET_KEY, VIEWER_SAVE_PNG_KEY,
    VIEWER_SAVE_SVG_KEY, VIEWER_SOURCE_KEY, VIEWER_STATUS_KEY, VIEWER_TITLE_KEY, VIEWER_TOGGLE_KEY,
    VIEWER_ZOOM_IN_KEY, VIEWER_ZOOM_LEVEL_KEY, VIEWER_ZOOM_OUT_KEY,
};
use super::{
    BARE, DiagramMeta, SHIFT, copy_image_key, copy_source_key, diagram_key, expand_key,
    focused_key, metadata, msg_key, save_png_key, save_svg_key, send_key, settle_frames,
    source_key, toggle_key, top_level_block_ranges,
};
use crate::fixtures;
use crate::os::Recorded;
use crate::testing::{
    Opened, Opening, asked, element, find, hand, land, pose, press, running, settings_as, text_of,
    within,
};
use crate::theme::{self, Form, Theme};
use crate::window::Window;

const CTRL: Mods = Mods {
    shift: false,
    ctrl: true,
    alt: false,
    cmd: false,
    logo: false,
};

fn primary_mods(window: &Window) -> Mods {
    if window.platform == crate::platform::Platform::Mac {
        Mods {
            shift: false,
            ctrl: false,
            alt: false,
            cmd: true,
            logo: false,
        }
    } else {
        CTRL
    }
}

fn primary_shift_mods(window: &Window) -> Mods {
    let mut mods = primary_mods(window);
    mods.shift = true;
    mods
}

fn open_session_recorded(
    snapshot: &SessionSnapshot,
    os: Form,
    edit: impl FnOnce(&mut EffectiveSettings),
) -> (Runtime<Window>, Recorded) {
    let (rt, _, recorded) = super::open_session_recorded(snapshot, os, edit);
    (rt, recorded)
}

fn secondary_press(rt: &mut Runtime<Window>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to secondary-press keyed {key:?}"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
}

fn popup_items(rt: &Runtime<Window>) -> Vec<(String, String)> {
    rt.popup_menu()
        .map(|menu| {
            menu.entries()
                .iter()
                .filter_map(|entry| match entry {
                    PopupEntry::Item(item) => Some((item.id().to_owned(), item.title().to_owned())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn snapshot_with_agent_markdown(markdown: &str) -> (SessionSnapshot, MessageId) {
    let session = fixtures::session();
    let mut snapshot = fixtures::snapshot(&session, "Mermaid actions");
    let turn = fixtures::turn(TurnStatus::Completed);
    let turn_id = turn.id;
    snapshot.turns.push(turn);
    fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::User,
        MessageStatus::Completed,
        "Show diagram",
    );
    let msg_id = fixtures::say(
        &mut snapshot,
        turn_id,
        MessageRole::Agent,
        MessageStatus::Completed,
        markdown,
    );
    (snapshot, msg_id)
}

/// Minimal XML attribute extractor (matching whole attribute names preceded by whitespace)
/// for verifying exported SVG bounds and labels independently.
fn extract_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(r#" {name}=""#);
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

/// Parses an exported SVG root `<svg ...>` header and returns `(width, height, viewBox)`.
fn parse_svg_bounds(svg: &str) -> (f32, f32, [f32; 4]) {
    let trimmed = svg.trim();
    assert!(
        trimmed.starts_with("<svg ") && trimmed.ends_with("</svg>"),
        "SVG must start with <svg and end with </svg>"
    );
    let header_end = trimmed.find('>').expect("closing > on <svg>");
    let header = &trimmed[..=header_end];
    assert!(
        header.contains(r#"xmlns="http://www.w3.org/2000/svg""#),
        "SVG must declare SVG namespace"
    );
    let width: f32 = extract_attr(header, "width")
        .expect("SVG width attribute")
        .parse()
        .expect("numeric SVG width");
    let height: f32 = extract_attr(header, "height")
        .expect("SVG height attribute")
        .parse()
        .expect("numeric SVG height");
    let vb_parts: Vec<f32> = extract_attr(header, "viewBox")
        .expect("SVG viewBox attribute")
        .split_whitespace()
        .map(|part| part.parse().expect("numeric viewBox value"))
        .collect();
    assert_eq!(vb_parts.len(), 4, "viewBox must have 4 numbers");
    (
        width,
        height,
        [vb_parts[0], vb_parts[1], vb_parts[2], vb_parts[3]],
    )
}

#[derive(Clone, Copy, Debug)]
struct SvgAffine {
    sx: f32,
    sy: f32,
    tx: f32,
    ty: f32,
}

impl SvgAffine {
    const IDENTITY: Self = Self {
        sx: 1.0,
        sy: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    fn then(self, inner: Self) -> Self {
        Self {
            sx: self.sx * inner.sx,
            sy: self.sy * inner.sy,
            tx: self.tx + self.sx * inner.tx,
            ty: self.ty + self.sy * inner.ty,
        }
    }

    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (self.tx + self.sx * x, self.ty + self.sy * y)
    }

    fn parse_transform(attr: &str) -> Self {
        let mut out = Self::IDENTITY;
        let mut rest = attr;
        while let Some(open) = rest.find('(') {
            let name = rest[..open].split_whitespace().last().unwrap_or("");
            let after = &rest[open + 1..];
            let Some(close) = after.find(')') else {
                break;
            };
            let nums: Vec<f32> = after[..close]
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<f32>().expect("numeric SVG transform arg"))
                .collect();
            let step = match name {
                "translate" => Self {
                    sx: 1.0,
                    sy: 1.0,
                    tx: nums.first().copied().unwrap_or(0.0),
                    ty: nums.get(1).copied().unwrap_or(0.0),
                },
                "scale" => {
                    let sx = nums.first().copied().unwrap_or(1.0);
                    let sy = nums.get(1).copied().unwrap_or(sx);
                    Self {
                        sx,
                        sy,
                        tx: 0.0,
                        ty: 0.0,
                    }
                }
                _ => Self::IDENTITY,
            };
            out = out.then(step);
            rest = &after[close + 1..];
        }
        out
    }
}

#[derive(Clone, Debug)]
struct ParsedSvgLabel {
    text: String,
    x: f32,
    y: f32,
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Strips inline XML tags inside a `<text>` or `<tspan>` body (such as nested monospace `<tspan>`
/// code spans) while keeping their text content.
fn strip_inner_xml_tags(mut s: &str) -> String {
    let mut out = String::new();
    while let Some(lt) = s.find('<') {
        out.push_str(&s[..lt]);
        let Some(gt) = s[lt..].find('>') else {
            break;
        };
        s = &s[lt + gt + 1..];
    }
    out.push_str(s);
    unescape_xml(&out)
}

/// Parses every `<text>` and positioned `<tspan>` label in `svg`, applying the active `<g transform="...">`
/// stack to compute each label's final root-SVG `(x, y)` coordinates.
fn parse_svg_labels(svg: &str) -> Vec<ParsedSvgLabel> {
    let mut stack = vec![SvgAffine::IDENTITY];
    let mut labels = Vec::new();
    let mut rest = svg;

    while let Some(lt) = rest.find('<') {
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("</g>") {
            if stack.len() > 1 {
                stack.pop();
            }
            rest = after;
            continue;
        }
        let Some(gt) = rest.find('>') else {
            break;
        };
        let tag = &rest[..=gt];
        if tag.starts_with("<g") && !tag.ends_with("/>") {
            let local = extract_attr(tag, "transform")
                .map(SvgAffine::parse_transform)
                .unwrap_or(SvgAffine::IDENTITY);
            let combined = stack
                .last()
                .copied()
                .unwrap_or(SvgAffine::IDENTITY)
                .then(local);
            stack.push(combined);
            rest = &rest[gt + 1..];
            continue;
        }
        if tag.starts_with("<text ") {
            let active = stack.last().copied().unwrap_or(SvgAffine::IDENTITY);
            let base_x: Option<f32> =
                extract_attr(tag, "x").map(|s| s.parse().expect("numeric <text> x"));
            let base_y: Option<f32> =
                extract_attr(tag, "y").map(|s| s.parse().expect("numeric <text> y"));
            let after_open = &rest[gt + 1..];
            let close = after_open.find("</text>").expect("closing </text>");
            let inner = &after_open[..close];

            // Multi-line labels emit `<tspan x="..." y="...">line</tspan>` elements; inline code
            // spans emit `<tspan font-family="...">code</tspan>` without `y`.
            let mut has_positioned_tspan = false;
            let mut scan = inner;
            while let Some(ts) = scan.find("<tspan ") {
                let ts_rest = &scan[ts..];
                let ts_gt = ts_rest.find('>').expect("closing > on <tspan>");
                let ts_tag = &ts_rest[..=ts_gt];
                let ts_body_start = ts_gt + 1;
                let ts_close = ts_rest[ts_body_start..]
                    .find("</tspan>")
                    .expect("closing </tspan>");
                let ts_body = &ts_rest[ts_body_start..ts_body_start + ts_close];
                if let Some(y_str) = extract_attr(ts_tag, "y") {
                    has_positioned_tspan = true;
                    let lx: f32 = extract_attr(ts_tag, "x")
                        .map(|s| s.parse().expect("numeric <tspan> x"))
                        .or(base_x)
                        .expect("<tspan> or parent <text> must have x");
                    let ly: f32 = y_str.parse().expect("numeric <tspan> y");
                    let (x, y) = active.apply(lx, ly);
                    labels.push(ParsedSvgLabel {
                        text: strip_inner_xml_tags(ts_body),
                        x,
                        y,
                    });
                }
                scan = &ts_rest[ts_body_start + ts_close + "</tspan>".len()..];
            }
            if !has_positioned_tspan {
                let lx = base_x.expect("<text> x attribute");
                let ly = base_y.expect("<text> y attribute");
                let (x, y) = active.apply(lx, ly);
                labels.push(ParsedSvgLabel {
                    text: strip_inner_xml_tags(inner),
                    x,
                    y,
                });
            }
            rest = &after_open[close + "</text>".len()..];
            continue;
        }
        rest = &rest[gt + 1..];
    }
    labels
}

/// Checks that rendered high-contrast glyph ink appears in the PNG around the SVG-mapped label
/// anchor `(svg_x, svg_y)` (bright ink on dark card in dark theme; dark ink on light card in light).
fn assert_png_has_label_ink(
    rgba: &[u8],
    png_w: u32,
    png_h: u32,
    svg_w: f32,
    svg_h: f32,
    label: &ParsedSvgLabel,
    dark: bool,
) {
    let scale_x = png_w as f32 / svg_w;
    let scale_y = png_h as f32 / svg_h;
    let cx = (label.x * scale_x).round() as i32;
    let cy = (label.y * scale_y).round() as i32;
    // SVG `y` is the text baseline; glyphs sit primarily above `cy` and span around `cx`.
    let x0 = (cx - (40.0 * scale_x) as i32).max(0) as u32;
    let x1 = (cx + (40.0 * scale_x) as i32).min(png_w as i32 - 1) as u32;
    let y0 = (cy - (18.0 * scale_y) as i32).max(0) as u32;
    let y1 = (cy + (6.0 * scale_y) as i32).min(png_h as i32 - 1) as u32;

    let mut min_luma = 255u32;
    let mut max_luma = 0u32;
    let mut ink_pixels = 0usize;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let idx = ((y * png_w + x) * 4) as usize;
            let luma = (299 * u32::from(rgba[idx])
                + 587 * u32::from(rgba[idx + 1])
                + 114 * u32::from(rgba[idx + 2]))
                / 1000;
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);
            if (dark && luma >= 150) || (!dark && luma <= 105) {
                ink_pixels += 1;
            }
        }
    }
    let contrast = max_luma.saturating_sub(min_luma);
    assert!(
        ink_pixels >= 12 && contrast >= 60,
        "expected rendered glyph ink for {:?} at SVG ({:.1},{:.1}) -> PNG ({cx},{cy}) (dark={dark}): ink_pixels={ink_pixels}, luma={min_luma}..{max_luma}",
        label.text,
        label.x,
        label.y,
    );
}

/// Decodes PNG bytes independently with the `png` crate, returning `(width, height, rgba)`.
fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "PNG must begin with valid PNG signature"
    );
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("valid PNG header and chunks");
    let info = reader.info();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    let mut buf = vec![0u8; reader.output_buffer_size().expect("PNG buffer size")];
    let frame = reader.next_frame(&mut buf).expect("decode PNG frame");
    buf.truncate(frame.buffer_size());
    (frame.width, frame.height, buf)
}

#[test]
fn suggested_filename_sanitizes_titles_kinds_punctuation_and_reserved_names() {
    let titled = metadata("flowchart LR\n  title Sync Flow / v2: Auth?\n  A --> B");
    assert_eq!(suggested_filename(&titled, "svg"), "sync-flow-v2-auth.svg");
    assert_eq!(suggested_filename(&titled, ".png"), "sync-flow-v2-auth.png");

    let untitled = metadata("sequenceDiagram\n  A->>B: Hi");
    assert_eq!(suggested_filename(&untitled, "svg"), "sequence-diagram.svg");

    let reserved = DiagramMeta {
        kind: "Flowchart",
        title: Some("CON".to_owned()),
    };
    assert_eq!(suggested_filename(&reserved, "svg"), "diagram.svg");

    let symbols_only = DiagramMeta {
        kind: "Flowchart",
        title: Some("/// ... :::".to_owned()),
    };
    assert_eq!(suggested_filename(&symbols_only, "png"), "diagram.png");
}

#[test]
fn toolbar_exposes_all_six_actions_with_accessible_labels_and_executes_each() {
    let source = "flowchart LR\n  title Sync flow\n  Client[Desktop] --> Server[Local server]\n  Server --> Store[(SQLite)]";
    let markdown = format!("```mermaid\n{source}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |_| ());

    let row = msg_key(msg_id);
    let d_key = diagram_key(&row, 0);
    let t_key = toggle_key(&row, 0);
    let e_key = expand_key(&row, 0);
    let cs_key = copy_source_key(&row, 0);
    let ci_key = copy_image_key(&row, 0);
    let svg_key = save_svg_key(&row, 0);
    let png_key = save_png_key(&row, 0);

    // Every toolbar control is a labelled accessible button.
    for (key, expected_label) in [
        (&t_key, "Show source, Flowchart: Sync flow"),
        (&e_key, "Expand, Flowchart: Sync flow"),
        (&cs_key, "Copy source, Flowchart: Sync flow"),
        (&ci_key, "Copy image, Flowchart: Sync flow"),
        (&svg_key, "Save as SVG, Flowchart: Sync flow"),
        (&png_key, "Save as PNG, Flowchart: Sync flow"),
    ] {
        let el = element(&rt, key);
        assert_eq!(el.role, "button", "toolbar control {key} must be a button");
        assert_eq!(el.label.as_deref(), Some(expected_label));
    }

    // 1. Copy source yields raw Mermaid syntax alone (no Markdown fence).
    press(&mut rt, &cs_key);
    settle_frames(&mut rt);
    assert_eq!(recorded.copied.borrow().as_slice(), [source]);
    assert!(!recorded.copied.borrow()[0].contains("```"));

    // 2. Copy image writes a valid non-blank PNG to the clipboard service.
    press(&mut rt, &ci_key);
    settle_frames(&mut rt);
    assert_eq!(recorded.copied_images.borrow().len(), 1);
    let (img_w, img_h, _) = decode_png(&recorded.copied_images.borrow()[0]);
    assert!(
        img_w >= 100 && img_h >= 60,
        "copied PNG dimensions: {img_w}x{img_h}"
    );

    // 3. Save as SVG and Save as PNG request Save dialogs with safe filenames and record payloads
    // without touching the OS filesystem.
    let svg_path = PathBuf::from("virtual-dir/sync-flow.svg");
    let png_path = PathBuf::from("virtual-dir/sync-flow.png");
    recorded
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(svg_path.clone())));
    recorded
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(png_path.clone())));

    press(&mut rt, &svg_key);
    settle_frames(&mut rt);
    press(&mut rt, &png_key);
    settle_frames(&mut rt);

    {
        let saves = recorded.save_requests.borrow();
        assert_eq!(saves.len(), 2);
        assert_eq!(saves[0].request.file_name, "sync-flow.svg");
        assert_eq!(saves[0].request.extension, "svg");
        assert!(
            std::str::from_utf8(&saves[0].bytes)
                .unwrap()
                .starts_with("<svg ")
        );
        assert_eq!(saves[1].request.file_name, "sync-flow.png");
        assert_eq!(saves[1].request.extension, "png");
        assert!(saves[1].bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
    assert!(
        !svg_path.exists(),
        "recording stand-in must not write to OS disk"
    );
    assert!(
        !png_path.exists(),
        "recording stand-in must not write to OS disk"
    );

    // 4. Toggle source and back.
    press(&mut rt, &t_key);
    settle_frames(&mut rt);
    assert!(find(&rt, &source_key(&row, 0)).is_some());
    assert_eq!(
        element(&rt, &t_key).label.as_deref(),
        Some("Show diagram, Flowchart: Sync flow")
    );
    press(&mut rt, &t_key);
    settle_frames(&mut rt);
    assert!(find(&rt, &source_key(&row, 0)).is_none());
    assert!(
        within(&rt, &d_key)
            .iter()
            .any(|e| e.key.as_deref() == Some("card"))
    );

    // 5. Expand opens the full-window vector viewer, Close dismisses it.
    press(&mut rt, &e_key);
    settle_frames(&mut rt);
    assert!(rt.state.mermaid_viewer_open());
    assert_eq!(element(&rt, VIEWER_KEY).role, "dialog");
    press(&mut rt, VIEWER_CLOSE_KEY);
    settle_frames(&mut rt);
    assert!(!rt.state.mermaid_viewer_open());
}

#[test]
fn context_menu_exposes_semantic_commands_inline_fallback_and_in_viewer() {
    let valid = "flowchart LR\n  title Pipeline\n  In[Ingest] --> Out[Publish]";
    let unsupported = "kanban\n  Backlog";
    let markdown = format!("```mermaid\n{valid}\n```\n\n```mermaid\n{unsupported}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |_| ());

    let row = msg_key(msg_id);
    let d0 = diagram_key(&row, 0);
    let d1 = diagram_key(&row, 1);

    // 1. Secondary press on rendered diagram offers all 6 semantic commands.
    secondary_press(&mut rt, &d0);
    let items = popup_items(&rt);
    assert_eq!(
        items,
        vec![
            (
                SemanticCommandId::DiagramExpand.as_str().to_owned(),
                "Expand".to_owned()
            ),
            (
                SemanticCommandId::DiagramSourceToggle.as_str().to_owned(),
                "Show source".to_owned(),
            ),
            (
                SemanticCommandId::DiagramCopySource.as_str().to_owned(),
                "Copy source".to_owned(),
            ),
            (
                SemanticCommandId::DiagramCopyImage.as_str().to_owned(),
                "Copy image".to_owned(),
            ),
            (
                SemanticCommandId::DiagramSaveSvg.as_str().to_owned(),
                "Save as SVG".to_owned(),
            ),
            (
                SemanticCommandId::DiagramSavePng.as_str().to_owned(),
                "Save as PNG".to_owned(),
            ),
        ]
    );

    // Copy source via context menu.
    rt.resolve_popup(Some(SemanticCommandId::DiagramCopySource.as_str()))
        .unwrap();
    settle_frames(&mut rt);
    assert_eq!(recorded.copied.borrow().as_slice(), [valid]);

    // Toggle source via context menu, verify menu updates label to "Show diagram".
    secondary_press(&mut rt, &d0);
    rt.resolve_popup(Some(SemanticCommandId::DiagramSourceToggle.as_str()))
        .unwrap();
    settle_frames(&mut rt);
    assert!(find(&rt, &source_key(&row, 0)).is_some());

    secondary_press(&mut rt, &d0);
    assert!(popup_items(&rt).iter().any(|(id, label)| {
        id == SemanticCommandId::DiagramSourceToggle.as_str() && label == "Show diagram"
    }));
    // Expand via context menu.
    rt.resolve_popup(Some(SemanticCommandId::DiagramExpand.as_str()))
        .unwrap();
    settle_frames(&mut rt);
    assert!(rt.state.mermaid_viewer_open());

    // 2. Context menu inside the expanded viewer offers source toggle, copy, export, fit & reset.
    secondary_press(&mut rt, VIEWER_CANVAS_KEY);
    let viewer_items = popup_items(&rt);
    let viewer_ids: Vec<&str> = viewer_items.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        viewer_ids,
        vec![
            SemanticCommandId::DiagramSourceToggle.as_str(),
            SemanticCommandId::DiagramCopySource.as_str(),
            SemanticCommandId::DiagramCopyImage.as_str(),
            SemanticCommandId::DiagramSaveSvg.as_str(),
            SemanticCommandId::DiagramSavePng.as_str(),
            SemanticCommandId::DiagramViewerFit.as_str(),
            SemanticCommandId::DiagramViewerReset.as_str(),
        ]
    );
    rt.resolve_popup(Some(SemanticCommandId::DiagramCopyImage.as_str()))
        .unwrap();
    settle_frames(&mut rt);
    assert_eq!(recorded.copied_images.borrow().len(), 1);

    // 2b. Context menu inside the expanded viewer in source mode offers Show diagram, copy & save
    // (without diagram-only Fit / Reset entries) and toggles back to diagram mode.
    press(&mut rt, VIEWER_TOGGLE_KEY);
    settle_frames(&mut rt);
    assert!(find(&rt, VIEWER_SOURCE_KEY).is_some());
    secondary_press(&mut rt, VIEWER_SOURCE_KEY);
    let source_menu = popup_items(&rt);
    assert_eq!(
        source_menu,
        vec![
            (
                SemanticCommandId::DiagramSourceToggle.as_str().to_owned(),
                "Show diagram".to_owned(),
            ),
            (
                SemanticCommandId::DiagramCopySource.as_str().to_owned(),
                "Copy source".to_owned(),
            ),
            (
                SemanticCommandId::DiagramCopyImage.as_str().to_owned(),
                "Copy image".to_owned(),
            ),
            (
                SemanticCommandId::DiagramSaveSvg.as_str().to_owned(),
                "Save as SVG".to_owned(),
            ),
            (
                SemanticCommandId::DiagramSavePng.as_str().to_owned(),
                "Save as PNG".to_owned(),
            ),
        ]
    );
    rt.resolve_popup(Some(SemanticCommandId::DiagramSourceToggle.as_str()))
        .unwrap();
    settle_frames(&mut rt);
    assert!(find(&rt, VIEWER_CANVAS_KEY).is_some());

    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.mermaid_viewer_open());

    // 3. Context menu on unsupported fallback diagram offers Copy source (and not Expand/Export).
    secondary_press(&mut rt, &d1);
    let fallback_items = popup_items(&rt);
    assert_eq!(
        fallback_items,
        vec![(
            SemanticCommandId::DiagramCopySource.as_str().to_owned(),
            "Copy source".to_owned(),
        )]
    );
    rt.resolve_popup(Some(SemanticCommandId::DiagramCopySource.as_str()))
        .unwrap();
    settle_frames(&mut rt);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some(unsupported)
    );
}

#[test]
fn keyboard_equivalents_navigate_toolbar_trigger_actions_and_keep_transcript_one_tab_stop() {
    let source = "flowchart TD\n  title Keyboard flow\n  Start --> Finish";
    let markdown = format!("```mermaid\n{source}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |_| ());
    rt.set_full_keyboard_access(true);
    settle_frames(&mut rt);

    let row = msg_key(msg_id);
    let t0 = toggle_key(&row, 0);
    let e0 = expand_key(&row, 0);
    let cs0 = copy_source_key(&row, 0);
    let ci0 = copy_image_key(&row, 0);
    let svg0 = save_svg_key(&row, 0);
    let png0 = save_png_key(&row, 0);

    // Enter Transcript with Shift+Tab, move down onto diagram 0's primary toolbar button.
    send_key(&mut rt, Key::Tab, SHIFT);
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(t0.as_str()));

    // Right arrow walks across all 6 toolbar buttons; Left arrow walks back.
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(e0.as_str()));
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(cs0.as_str()));
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(ci0.as_str()));
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(svg0.as_str()));
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(png0.as_str()));
    send_key(&mut rt, Key::Left, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(svg0.as_str()));
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(png0.as_str()));

    // Tab from any toolbar button returns straight to composer (Transcript stays one Tab stop).
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));

    // Shift+Tab re-enters Transcript at the latest row; Down + Right walks back to Expand.
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(format!("{row}-focus").as_str())
    );
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(t0.as_str()));
    send_key(&mut rt, Key::Right, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some(e0.as_str()));

    // Keyboard equivalents while focused on a diagram button:
    // `s` toggles source, `c` copies raw source, `i` copies image, `v`/`mod+s` saves SVG,
    // `p`/`mod+shift+s` saves PNG, `e` expands and Esc restores focus to `e0`.
    send_key(&mut rt, Key::Text("s".into()), BARE);
    assert!(find(&rt, &source_key(&row, 0)).is_some());
    send_key(&mut rt, Key::Text("s".into()), BARE);
    assert!(find(&rt, &source_key(&row, 0)).is_none());

    send_key(&mut rt, Key::Text("c".into()), BARE);
    assert_eq!(recorded.copied.borrow().as_slice(), [source]);

    send_key(&mut rt, Key::Text("i".into()), BARE);
    assert_eq!(recorded.copied_images.borrow().len(), 1);

    send_key(&mut rt, Key::Text("v".into()), BARE);
    send_key(&mut rt, Key::Text("p".into()), BARE);
    let pmods = primary_mods(&rt.state);
    let psmods = primary_shift_mods(&rt.state);
    send_key(&mut rt, Key::Command('s'), pmods);
    send_key(&mut rt, Key::Command('s'), psmods);
    {
        let saves = recorded.save_requests.borrow();
        assert_eq!(saves.len(), 4);
        assert_eq!(saves[0].request.extension, "svg");
        assert_eq!(saves[1].request.extension, "png");
        assert_eq!(saves[2].request.extension, "svg");
        assert_eq!(saves[3].request.extension, "png");
    }

    // Pressing Return on the focused Expand button opens the viewer; Esc restores focus to `e0`.
    send_key(&mut rt, Key::Enter, BARE);
    assert!(rt.state.mermaid_viewer_open());
    assert_eq!(focused_key(&rt).as_deref(), Some(VIEWER_CANVAS_KEY));

    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.mermaid_viewer_open());
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(e0.as_str()),
        "dismissing expanded viewer restores keyboard focus to originating Expand button"
    );
    assert_eq!(rt.state.model.key_surface(), KeySurface::Transcript);
}

#[test]
fn expanded_viewer_supports_pan_zoom_fit_reset_vector_quality_and_restores_focus() {
    // Wide multi-stage flowchart so Fit (< 100%) and Reset (100%) are clearly distinct.
    let source = concat!(
        "flowchart LR\n",
        "  title Wide architecture\n",
        "  N1[Browser client] --> N2[API gateway]\n",
        "  N2 --> N3[Auth service]\n",
        "  N3 --> N4[Session router]\n",
        "  N4 --> N5[Worker pool]\n",
        "  N5 --> N6[Event log]\n",
        "  N6 --> N7[Primary database]\n",
        "  N7 --> N8[Analytics warehouse]\n",
        "  N8 --> N9[Archive store]"
    );
    let markdown = format!("```mermaid\n{source}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |_| ());
    rt.set_full_keyboard_access(true);
    settle_frames(&mut rt);

    let row = msg_key(msg_id);
    let e0 = expand_key(&row, 0);

    // 1. Open from mouse click while composer holds focus -> Esc returns focus to composer.
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
    let scroll_target = e0.clone();
    rt.update(move |_, tx| tx.scroll_into_view(scroll_target));
    settle_frames(&mut rt);
    press(&mut rt, &e0);
    settle_frames(&mut rt);
    assert!(rt.state.mermaid_viewer_open());
    assert!(rt.state.overlay_open());

    // Accessibility: dialog role & accessible name, vector figure with node elements inside.
    let dialog = element(&rt, VIEWER_KEY);
    assert_eq!(dialog.role, "dialog");
    assert_eq!(
        dialog.label.as_deref(),
        Some("Flowchart: Wide architecture")
    );
    assert_eq!(
        text_of(&rt, VIEWER_TITLE_KEY),
        "Flowchart: Wide architecture"
    );

    let figure = element(&rt, VIEWER_FIGURE_KEY);
    assert_eq!(figure.role, "figure");
    assert_eq!(
        figure.label.as_deref(),
        Some("Flowchart: Wide architecture")
    );
    assert_eq!(
        figure.description.as_deref(),
        Some(source),
        "viewer figure carries Mermaid source description once"
    );
    assert_eq!(
        within(&rt, VIEWER_KEY)
            .iter()
            .filter(|e| e.role == "figure")
            .count(),
        1,
        "expanded viewer must not nest duplicate figure wrappers"
    );

    // Vector quality: real vector Mermaid node elements live inside the viewer figure (not a bitmap).
    assert!(
        within(&rt, VIEWER_FIGURE_KEY)
            .iter()
            .any(|e| e.key.as_deref() == Some("n:N1")),
        "expanded viewer renders native vector Mermaid nodes"
    );

    // Window chords (e.g. toggle sidebar) do not fire while viewer is open.
    let sidebar_before = rt.state.panes.sidebar.is_open();
    let pmods = primary_mods(&rt.state);
    send_key(&mut rt, Key::Command('b'), pmods);
    assert_eq!(rt.state.panes.sidebar.is_open(), sidebar_before);

    // 2. Starts fitted (`ZoomPanView::Fit`); zoom in to high zoom (> 300%) via button + keyboard + Ctrl-wheel.
    assert_eq!(rt.state.mermaid.viewer_zoom.view(), ZoomPanView::Fit);
    let initial_scale = rt.state.mermaid.viewer_zoom.scale();
    assert!(initial_scale > 0.0 && initial_scale <= 1.0);

    press(&mut rt, VIEWER_ZOOM_IN_KEY);
    settle_frames(&mut rt);
    let after_btn = rt.state.mermaid.viewer_zoom.scale();
    assert!(
        after_btn > initial_scale * 1.2,
        "Zoom in button increases scale: {initial_scale} -> {after_btn}"
    );

    for _ in 0..4 {
        send_key(&mut rt, Key::Text("+".into()), BARE);
    }
    let high_zoom = rt.state.mermaid.viewer_zoom.scale();
    assert!(
        high_zoom >= 3.0,
        "repeated zoom reaches high zoom (>= 300%): {high_zoom}"
    );
    let readout = text_of(&rt, VIEWER_ZOOM_LEVEL_KEY);
    assert!(
        readout.ends_with('%'),
        "zoom readout shows percentage: {readout:?}"
    );

    // At high zoom, vector node elements remain mounted with crisp vector transforms.
    assert!(
        within(&rt, VIEWER_FIGURE_KEY)
            .iter()
            .any(|e| e.key.as_deref() == Some("n:N9")),
        "vector diagram nodes stay live at high zoom"
    );

    // Ctrl + wheel zooms further.
    let (cx, cy) = rt.find(VIEWER_CANVAS_KEY).expect("viewer canvas");
    rt.wheel_event(WheelEvent::new(0.0, 24.0).at(cx, cy).mods(CTRL));
    settle_frames(&mut rt);
    assert!(
        rt.state.mermaid.viewer_zoom.scale() > high_zoom,
        "Ctrl+wheel zooms in about pointer"
    );

    // 3. Pan with keyboard arrow keys AND pointer drag.
    let pan_before = rt.state.mermaid.viewer_zoom.resolved().1;
    send_key(&mut rt, Key::Right, BARE);
    send_key(&mut rt, Key::Down, BARE);
    let pan_after_keys = rt.state.mermaid.viewer_zoom.resolved().1;
    assert_ne!(
        pan_after_keys, pan_before,
        "arrow keys pan zoomed diagram: {pan_before:?} -> {pan_after_keys:?}"
    );

    rt.pointer_down(cx, cy);
    rt.pointer_move(cx + 60.0, cy + 40.0);
    rt.pointer_up(cx + 60.0, cy + 40.0);
    settle_frames(&mut rt);
    let pan_after_drag = rt.state.mermaid.viewer_zoom.resolved().1;
    assert_ne!(
        pan_after_drag, pan_after_keys,
        "pointer drag pans zoomed diagram: {pan_after_keys:?} -> {pan_after_drag:?}"
    );

    // 4. Zoom out steps scale down.
    let before_out = rt.state.mermaid.viewer_zoom.scale();
    press(&mut rt, VIEWER_ZOOM_OUT_KEY);
    settle_frames(&mut rt);
    assert!(rt.state.mermaid.viewer_zoom.scale() < before_out);

    // 5. Reset returns to 100% actual size (scale == 1.0, pan == [0, 0]).
    press(&mut rt, VIEWER_RESET_KEY);
    settle_frames(&mut rt);
    assert!((rt.state.mermaid.viewer_zoom.scale() - 1.0).abs() < 1e-3);
    assert_eq!(rt.state.mermaid.viewer_zoom.resolved().1, [0.0, 0.0]);
    assert_eq!(text_of(&rt, VIEWER_ZOOM_LEVEL_KEY), "100%");

    // 6. Fit returns to ZoomPanView::Fit centered at [0, 0].
    press(&mut rt, VIEWER_FIT_KEY);
    settle_frames(&mut rt);
    assert_eq!(rt.state.mermaid.viewer_zoom.view(), ZoomPanView::Fit);
    assert_eq!(rt.state.mermaid.viewer_zoom.resolved().1, [0.0, 0.0]);

    // Keyboard `r` resets to 100% and `f` fits again.
    send_key(&mut rt, Key::Text("r".into()), BARE);
    assert!((rt.state.mermaid.viewer_zoom.scale() - 1.0).abs() < 1e-3);
    send_key(&mut rt, Key::Text("f".into()), BARE);
    assert_eq!(rt.state.mermaid.viewer_zoom.view(), ZoomPanView::Fit);

    // 7. Source toggle and copy/save actions inside the expanded viewer.
    press(&mut rt, VIEWER_TOGGLE_KEY);
    settle_frames(&mut rt);
    assert_eq!(
        text_of(&rt, VIEWER_TITLE_KEY),
        "Flowchart: Wide architecture · source"
    );
    assert!(find(&rt, VIEWER_SOURCE_KEY).is_some());
    assert!(text_of(&rt, VIEWER_SOURCE_KEY).contains("Browser client"));

    press(&mut rt, VIEWER_COPY_SOURCE_KEY);
    settle_frames(&mut rt);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some(source)
    );
    assert_eq!(text_of(&rt, VIEWER_STATUS_KEY), "Copied source");

    press(&mut rt, VIEWER_TOGGLE_KEY);
    settle_frames(&mut rt);
    assert!(find(&rt, VIEWER_CANVAS_KEY).is_some());

    press(&mut rt, VIEWER_COPY_IMAGE_KEY);
    settle_frames(&mut rt);
    assert_eq!(recorded.copied_images.borrow().len(), 1);
    assert_eq!(text_of(&rt, VIEWER_STATUS_KEY), "Copied image");

    recorded
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(PathBuf::from("wide.svg"))));
    recorded
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(PathBuf::from("wide.png"))));
    press(&mut rt, VIEWER_SAVE_SVG_KEY);
    settle_frames(&mut rt);
    assert_eq!(text_of(&rt, VIEWER_STATUS_KEY), "Saved wide.svg");
    press(&mut rt, VIEWER_SAVE_PNG_KEY);
    settle_frames(&mut rt);
    assert_eq!(text_of(&rt, VIEWER_STATUS_KEY), "Saved wide.png");

    // 8. Esc dismisses and restores focus back to composer.
    send_key(&mut rt, Key::Escape, BARE);
    assert!(!rt.state.mermaid_viewer_open());
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
}

#[test]
fn copy_source_yields_raw_mermaid_while_markdown_copy_retains_fence_and_visible_selection_follows_settings()
 {
    let raw_mermaid = "flowchart LR\n  A[Alpha] --> B[Beta]";
    let markdown = format!("Before diagram.\n\n```mermaid\n{raw_mermaid}\n```\n\nAfter diagram.");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let row = msg_key(msg_id);
    let text_root = crate::transcript::text_key(&row);

    // 1. Under `TextSelectionPlainText::Markdown`: selecting the whole Markdown message copies raw
    // Markdown retaining the ```mermaid fence verbatim (both via composer Ctrl/Cmd+C and native copy).
    let (mut rt_md, rec_md) = open_session_recorded(&snapshot, Form::Dark, |s| {
        s.text_selection.plain_text = TextSelectionPlainText::Markdown;
    });
    rt_md.update({
        let text_root = text_root.clone();
        move |_, tx| tx.select_all_text(text_root)
    });
    settle_frames(&mut rt_md);

    let pmods = primary_mods(&rt_md.state);
    send_key(&mut rt_md, Key::Command('c'), pmods);
    let copied_md = rec_md
        .copied
        .borrow()
        .last()
        .cloned()
        .expect("Markdown-mode copy wrote to clipboard");
    assert_eq!(
        copied_md, markdown,
        "Markdown copying must retain the ```mermaid fence verbatim"
    );

    // Copy source button still yields raw Mermaid syntax alone (no fence) even under Markdown setting.
    press(&mut rt_md, &copy_source_key(&row, 0));
    settle_frames(&mut rt_md);
    assert_eq!(
        rec_md.copied.borrow().last().map(String::as_str),
        Some(raw_mermaid)
    );
    assert!(!rec_md.copied.borrow().last().unwrap().contains("```"));

    // 2. Under `TextSelectionPlainText::Visible` (default): selecting the message copies visible
    // prose without adding Markdown fences or toolbar button labels.
    let (mut rt_vis, rec_vis) = open_session_recorded(&snapshot, Form::Dark, |s| {
        s.text_selection.plain_text = TextSelectionPlainText::Visible;
    });
    rt_vis.update({
        let text_root = text_root.clone();
        move |_, tx| tx.select_all_text(text_root)
    });
    settle_frames(&mut rt_vis);

    let pmods = primary_mods(&rt_vis.state);
    send_key(&mut rt_vis, Key::Command('c'), pmods);
    let copied_vis = rec_vis
        .copied
        .borrow()
        .last()
        .cloned()
        .expect("Visible-mode copy wrote to clipboard");
    assert!(copied_vis.contains("Before diagram."));
    assert!(copied_vis.contains("After diagram."));
    assert!(
        !copied_vis.contains("```mermaid"),
        "Visible selection must not inject Markdown fences: {copied_vis:?}"
    );
    assert!(
        !copied_vis.contains("Expand") && !copied_vis.contains("Save as SVG"),
        "Ordinary text selection must exclude diagram toolbar controls: {copied_vis:?}"
    );

    // 3. Partial selection inside toggled Mermaid source copies just that substring under Markdown mode too.
    press(&mut rt_md, &toggle_key(&row, 0));
    settle_frames(&mut rt_md);
    let src_path = within(&rt_md, &source_key(&row, 0))
        .into_iter()
        .find(|e| e.text.as_deref().is_some_and(|t| t.contains("Alpha")))
        .expect("selectable Mermaid source text")
        .path;
    let alpha_pos = raw_mermaid.find("Alpha").unwrap();
    rt_md.update(move |_, tx| tx.select_text(src_path, alpha_pos..alpha_pos + 5));
    settle_frames(&mut rt_md);
    let pmods = primary_mods(&rt_md.state);
    send_key(&mut rt_md, Key::Command('c'), pmods);
    assert_eq!(
        rec_md.copied.borrow().last().map(String::as_str),
        Some("Alpha"),
        "partial selection inside source block copies only the selected substring"
    );
}

#[test]
fn exported_svg_and_png_parse_independently_with_valid_bounds_labels_and_pixels() {
    // Include a multi-line node label (`<br/>`) so both `<text>` and nested `<tspan>` labels
    // inside transformed `<g>` groups are verified end-to-end.
    let source = concat!(
        "flowchart LR\n",
        "  title Checkout pipeline\n",
        "  Cart[Shopping cart] --> Pay[\"Payment<br/>gateway\"]\n",
        "  Pay --> Ship[Fulfillment]"
    );
    let markdown = format!("```mermaid\n{source}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let row = msg_key(msg_id);

    // Dark theme export via UI Save as SVG and Save as PNG buttons (recording stand-in captures bytes).
    let (mut rt_dark, rec_dark) = open_session_recorded(&snapshot, Form::Dark, |_| ());
    rec_dark
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(PathBuf::from("checkout-dark.svg"))));
    rec_dark
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(PathBuf::from("checkout-dark.png"))));
    press(&mut rt_dark, &save_svg_key(&row, 0));
    settle_frames(&mut rt_dark);
    press(&mut rt_dark, &save_png_key(&row, 0));
    settle_frames(&mut rt_dark);

    // Light theme export via UI Save as SVG and Save as PNG buttons.
    let (mut rt_light, rec_light) = open_session_recorded(&snapshot, Form::Light, |_| ());
    rec_light
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(PathBuf::from("checkout-light.svg"))));
    rec_light
        .posed_saves
        .borrow_mut()
        .push_back(Ok(Some(PathBuf::from("checkout-light.png"))));
    press(&mut rt_light, &save_svg_key(&row, 0));
    settle_frames(&mut rt_light);
    press(&mut rt_light, &save_png_key(&row, 0));
    settle_frames(&mut rt_light);

    let dark_saves = rec_dark.save_requests.borrow();
    let light_saves = rec_light.save_requests.borrow();
    assert_eq!(dark_saves.len(), 2);
    assert_eq!(light_saves.len(), 2);

    // Independently parse the exported SVG payloads.
    let dark_svg = std::str::from_utf8(&dark_saves[0].bytes).expect("UTF-8 dark SVG");
    let light_svg = std::str::from_utf8(&light_saves[0].bytes).expect("UTF-8 light SVG");
    assert_ne!(
        dark_svg, light_svg,
        "exported SVG follows the window's active light/dark theme"
    );

    let (svg_w, svg_h, vb) = parse_svg_bounds(dark_svg);
    assert!(
        svg_w >= 200.0 && svg_h >= 80.0,
        "SVG bounds: {svg_w}x{svg_h}"
    );
    assert_eq!(vb[0], 0.0);
    assert_eq!(vb[1], 0.0);
    assert!((vb[2] - svg_w).abs() < 0.1);
    assert!((vb[3] - svg_h).abs() < 0.1);

    assert!(dark_svg.contains("<rect "), "framed SVG contains card rect");
    assert!(
        dark_svg.contains("<path "),
        "SVG contains vector shape paths"
    );
    assert!(
        dark_svg.contains("<tspan "),
        "multi-line label must emit positioned <tspan> elements"
    );
    assert!(
        !dark_svg.contains("<script"),
        "exported SVG contains no scripts"
    );
    assert!(
        !dark_svg.contains("url("),
        "exported SVG contains no url() refs"
    );

    // Parse every `<text>` and `<tspan>` label applying enclosing `<g transform="...">` stacks,
    // and assert every transformed label coordinate lies strictly inside the SVG bounds.
    let parsed_labels = parse_svg_labels(dark_svg);
    for label in &parsed_labels {
        assert!(
            label.x >= 0.0 && label.x <= svg_w && label.y >= 0.0 && label.y <= svg_h,
            "transformed SVG label {:?} at ({}, {}) outside bounds {svg_w}x{svg_h}",
            label.text,
            label.x,
            label.y
        );
    }
    for expected in [
        "Checkout pipeline",
        "Shopping cart",
        "Payment",
        "gateway",
        "Fulfillment",
    ] {
        assert!(
            parsed_labels.iter().any(|l| l.text == expected),
            "parsed SVG labels {parsed_labels:?} missing expected label {expected:?}"
        );
    }

    // Independently decode the exported PNG payloads and verify dimensions + rendered label ink.
    let (png_w, png_h, dark_rgba) = decode_png(&dark_saves[1].bytes);
    let (l_png_w, l_png_h, light_rgba) = decode_png(&light_saves[1].bytes);
    assert_eq!((png_w, png_h), (l_png_w, l_png_h));

    // Exported at 2x HiDPI scale relative to SVG logical dimensions.
    let expected_w = (svg_w.ceil() * 2.0) as u32;
    let expected_h = (svg_h.ceil() * 2.0) as u32;
    assert!(
        png_w.abs_diff(expected_w) <= 6 && png_h.abs_diff(expected_h) <= 6,
        "PNG size {png_w}x{png_h} must match ~2x SVG bounds {expected_w}x{expected_h}"
    );
    assert_ne!(
        dark_rgba, light_rgba,
        "exported PNG follows the window's active light/dark theme"
    );

    // Verify every single parsed SVG label (title, single-line nodes, and multi-line lines)
    // actually rendered high-contrast glyph ink in both dark and light PNGs.
    for label in &parsed_labels {
        assert_png_has_label_ink(&dark_rgba, png_w, png_h, svg_w, svg_h, label, true);
        assert_png_has_label_ink(&light_rgba, png_w, png_h, svg_w, svg_h, label, false);
    }

    // Direct unit check on render_svg / render_png error handling for unsupported syntax.
    let styles = theme::styles(Theme::NEUTRAL, Form::Dark);
    assert!(render_svg("kanban\n  col", &styles.markdown).is_err());
    assert!(render_png("kanban\n  col", &styles.markdown, true).is_err());
}

#[test]
fn expanded_viewer_closes_on_session_change_and_sheets_reset() {
    let source = "flowchart LR\n  title Switch test\n  A[One] --> B[Two]";
    let markdown = format!("```mermaid\n{source}\n```\n");
    let (snap_a, msg_a) = snapshot_with_agent_markdown(&markdown);
    let (snap_b, _) = snapshot_with_agent_markdown("Second session with no diagram.");

    let Opened { mut rt, .. } = Opening::new().os(Form::Dark).open();
    let mut replies = running(&mut rt);
    land(&mut rt, settings_as(|_| ()));
    let request = asked(&mut replies)
        .into_iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ListSessions(request)) => Some(request),
            _ => None,
        })
        .expect("window asks for sessions");
    let now = shaman_protocol::SessionTimestamp::now();
    let sessions = vec![
        fixtures::listed_at(&snap_a.session, "Session A", now),
        fixtures::listed_at(&snap_b.session, "Session B", now),
    ];
    hand(&mut rt, RuntimeEvent::SessionsListed { request, sessions });

    let ref_a = SessionReference::new(Default::default(), snap_a.session.id);
    let ref_b = SessionReference::new(Default::default(), snap_b.session.id);
    press(&mut rt, &crate::sessions::key_of(&ref_a));
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_a.clone(),
            snapshot: Box::new(snap_a.clone()),
        },
    );
    settle_frames(&mut rt);

    // Open the expanded viewer on Session A.
    let row_a = msg_key(msg_a);
    press(&mut rt, &expand_key(&row_a, 0));
    settle_frames(&mut rt);
    assert!(rt.state.mermaid_viewer_open());

    // Switching to Session B closes the Mermaid viewer via poll_mermaid_viewer and never leaves
    // it lingering over Session B or holding stale focus from Session A.
    rt.update({
        let ref_b = ref_b.clone();
        move |window, _| window.open_session(ref_b)
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_b,
            snapshot: Box::new(snap_b),
        },
    );
    settle_frames(&mut rt);
    assert!(
        !rt.state.mermaid_viewer_open(),
        "switching sessions must close the expanded Mermaid viewer"
    );
    assert!(!rt.state.overlay_open());
    assert!(find(&rt, VIEWER_KEY).is_none());

    // Switch back to Session A, reopen the viewer, and verify `close_sheets_and_pickers` closes it.
    rt.update({
        let ref_a = ref_a.clone();
        move |window, _| window.open_session(ref_a)
    });
    hand(
        &mut rt,
        RuntimeEvent::SessionAttached {
            reference: ref_a,
            snapshot: Box::new(snap_a),
        },
    );
    settle_frames(&mut rt);
    press(&mut rt, &expand_key(&row_a, 0));
    settle_frames(&mut rt);
    assert!(rt.state.mermaid_viewer_open());

    rt.update(|window, _| window.close_sheets_and_pickers());
    settle_frames(&mut rt);
    assert!(
        !rt.state.mermaid_viewer_open(),
        "close_sheets_and_pickers must close the expanded Mermaid viewer"
    );
}

#[test]
fn failed_diagram_copy_source_is_keyboard_reachable_in_transcript() {
    let unsupported = "kanban\n  Backlog\n    Task 1";
    let markdown = format!("Here is a diagram:\n\n```mermaid\n{unsupported}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |_| ());
    rt.set_full_keyboard_access(true);
    settle_frames(&mut rt);

    let row = msg_key(msg_id);
    let cs0 = copy_source_key(&row, 0);

    // Enter Transcript with Shift+Tab, step Down onto the fallback diagram's Copy source button.
    send_key(&mut rt, Key::Tab, SHIFT);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(format!("{row}-focus").as_str())
    );
    send_key(&mut rt, Key::Down, BARE);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(cs0.as_str()),
        "failed diagram Copy source button must be keyboard-reachable in Transcript"
    );

    // Pressing Enter activates Copy source (raw syntax without fences).
    send_key(&mut rt, Key::Enter, BARE);
    assert_eq!(recorded.copied.borrow().as_slice(), [unsupported]);

    // Pressing `c` also copies raw source; `e` does not open the viewer for an unrenderable diagram.
    send_key(&mut rt, Key::Text("c".into()), BARE);
    assert_eq!(recorded.copied.borrow().len(), 2);
    send_key(&mut rt, Key::Text("e".into()), BARE);
    assert!(!rt.state.mermaid_viewer_open());

    // Transcript remains one Tab stop: Tab returns directly to composer.
    send_key(&mut rt, Key::Tab, BARE);
    assert_eq!(focused_key(&rt).as_deref(), Some("composer"));
}

#[test]
fn markdown_copy_aligns_blocks_with_lifted_images_and_interrupted_lists_beside_mermaid() {
    let raw_mermaid = "flowchart LR\n  A[Start] --> B[End]";

    // 1. Paragraph with an inline image (which Rune lifts into its own `Block::Image`, splitting
    // one CommonMark paragraph into three Rune blocks when not rewritten) followed by a Mermaid
    // fence and tail text.
    let with_image = format!(
        "Intro before image.\n![diagram note](https://example.com/a.png)\nText after image.\n\n```mermaid\n{raw_mermaid}\n```\n\nFinal note."
    );
    let expected_img_blocks = rune_kit::markdown::parse(&with_image).len();
    assert_eq!(
        expected_img_blocks, 5,
        "Rune splits lifted image paragraph into 3 blocks + mermaid + final para"
    );
    let img_ranges = top_level_block_ranges(&with_image, expected_img_blocks)
        .expect("block ranges align with Rune when paragraph contains a lifted image");
    assert_eq!(
        with_image[img_ranges[3].clone()].trim_end(),
        format!("```mermaid\n{raw_mermaid}\n```")
    );
    assert_eq!(with_image[img_ranges[4].clone()].trim_end(), "Final note.");

    // End-to-end window check for an unmatched URL image + Mermaid fence + tail paragraph:
    // `agent_message_view` rewrites unmatched images into links (3 Rune blocks instead of 5),
    // so both select-all copy and tail-paragraph-only copy must align with the rewritten blocks.
    let (img_snap, img_msg_id) = snapshot_with_agent_markdown(&with_image);
    let (mut rt_img, rec_img) = open_session_recorded(&img_snap, Form::Dark, |s| {
        s.text_selection.plain_text = TextSelectionPlainText::Markdown;
    });
    let img_row = msg_key(img_msg_id);
    let img_text_root = crate::transcript::text_key(&img_row);

    // 1a. Select-all copies the entire rendered Markdown retaining the ```mermaid fence AND tail.
    rt_img.update({
        let img_text_root = img_text_root.clone();
        move |_, tx| tx.select_all_text(img_text_root)
    });
    settle_frames(&mut rt_img);
    let pmods = primary_mods(&rt_img.state);
    send_key(&mut rt_img, Key::Command('c'), pmods);
    let expected_rewritten = crate::pictures::markdown::rewrite_unmatched_images(&with_image, &[]);
    assert_eq!(
        rec_img.copied.borrow().last().map(String::as_str),
        Some(expected_rewritten.as_ref()),
        "select-all with an unmatched URL image must retain both the ```mermaid fence and tail paragraph"
    );

    // 1b. Selecting only the tail paragraph ("Final note.") copies "Final note.", not a shifted block.
    let tail_el = within(&rt_img, &img_text_root)
        .into_iter()
        .find(|e| e.text.as_deref() == Some("Final note."))
        .expect("rendered tail paragraph element");
    let tail_path = tail_el.path;
    rt_img.update(move |_, tx| tx.select_text(tail_path, 0.."Final note.".len()));
    settle_frames(&mut rt_img);
    send_key(&mut rt_img, Key::Command('c'), pmods);
    assert_eq!(
        rec_img.copied.borrow().last().map(String::as_str),
        Some("Final note."),
        "tail-paragraph selection after an unmatched URL image must copy the tail block itself"
    );

    // 2. Paragraph interrupted by a `4. ` numbered list (which Rune splits into Para + List)
    // followed by a Mermaid fence and a trailing paragraph.
    let with_interrupt = format!(
        "**Follow-up steps**\n4. Check metrics\n5. Deploy fix\n\n```mermaid\n{raw_mermaid}\n```\n\nDone."
    );
    let expected_int_blocks = rune_kit::markdown::parse(&with_interrupt).len();
    assert_eq!(
        expected_int_blocks, 4,
        "Rune splits interrupted list paragraph into Para + List + Mermaid + Final para"
    );
    let int_ranges = top_level_block_ranges(&with_interrupt, expected_int_blocks)
        .expect("block ranges align with Rune when N. interrupts a paragraph");
    assert_eq!(
        with_interrupt[int_ranges[0].clone()].trim_end(),
        "**Follow-up steps**"
    );
    assert_eq!(
        with_interrupt[int_ranges[1].clone()].trim_end(),
        "4. Check metrics\n5. Deploy fix"
    );
    assert_eq!(
        with_interrupt[int_ranges[2].clone()].trim_end(),
        format!("```mermaid\n{raw_mermaid}\n```")
    );
    assert_eq!(with_interrupt[int_ranges[3].clone()].trim_end(), "Done.");

    // End-to-end check inside desktop Window: selecting across the interrupted-list + Mermaid
    // message under `TextSelectionPlainText::Markdown` preserves the exact fence and list text.
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&with_interrupt);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |s| {
        s.text_selection.plain_text = TextSelectionPlainText::Markdown;
    });
    let row = msg_key(msg_id);
    let text_root = crate::transcript::text_key(&row);
    rt.update(move |_, tx| tx.select_all_text(text_root));
    settle_frames(&mut rt);

    let pmods = primary_mods(&rt.state);
    send_key(&mut rt, Key::Command('c'), pmods);
    assert_eq!(
        recorded.copied.borrow().last().map(String::as_str),
        Some(with_interrupt.as_str())
    );
}

#[test]
fn save_cancellation_and_failure_report_cleanly_without_writing() {
    let source = "flowchart LR\n  A --> B";
    let markdown = format!("```mermaid\n{source}\n```\n");
    let (snapshot, msg_id) = snapshot_with_agent_markdown(&markdown);
    let (mut rt, recorded) = open_session_recorded(&snapshot, Form::Dark, |_| ());

    let row = msg_key(msg_id);
    press(&mut rt, &expand_key(&row, 0));
    settle_frames(&mut rt);
    assert!(rt.state.mermaid_viewer_open());

    // 1. Cancellation (`Ok(None)`): leaves status unset and writes nothing.
    recorded.posed_saves.borrow_mut().push_back(Ok(None));
    press(&mut rt, VIEWER_SAVE_SVG_KEY);
    settle_frames(&mut rt);
    assert_eq!(recorded.save_requests.borrow().len(), 1);
    assert!(find(&rt, VIEWER_STATUS_KEY).is_none());

    // 2. Dialog error (`Err(...)`): surfaces readable failure status inside viewer.
    recorded
        .posed_saves
        .borrow_mut()
        .push_back(Err("permission denied".to_owned()));
    press(&mut rt, VIEWER_SAVE_PNG_KEY);
    settle_frames(&mut rt);
    assert_eq!(
        text_of(&rt, VIEWER_STATUS_KEY),
        "Could not save diagram: permission denied"
    );
}

#[test]
fn mermaid_viewer_scene_renders_expanded_vector_diagram_with_accessible_dialog() {
    let Opened { mut rt, .. } = Opening::new().os(Form::Dark).open();
    pose(&mut rt, "mermaid-viewer");
    settle_frames(&mut rt);

    assert!(rt.state.mermaid_viewer_open());
    let dialog = element(&rt, VIEWER_KEY);
    assert_eq!(dialog.role, "dialog");
    assert_eq!(dialog.label.as_deref(), Some("Flowchart: Sync flow"));
    assert!(find(&rt, VIEWER_CANVAS_KEY).is_some());
    assert!(find(&rt, VIEWER_ZOOM_IN_KEY).is_some());
    assert!(find(&rt, VIEWER_ZOOM_OUT_KEY).is_some());
    assert!(find(&rt, VIEWER_FIT_KEY).is_some());
    assert!(find(&rt, VIEWER_RESET_KEY).is_some());
    assert!(find(&rt, VIEWER_COPY_SOURCE_KEY).is_some());
    assert!(find(&rt, VIEWER_COPY_IMAGE_KEY).is_some());
    assert!(find(&rt, VIEWER_SAVE_SVG_KEY).is_some());
    assert!(find(&rt, VIEWER_SAVE_PNG_KEY).is_some());
}
