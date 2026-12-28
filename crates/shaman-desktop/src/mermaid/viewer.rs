//! Expanded full-window vector viewer for desktop Mermaid diagrams (issue #1215).
//!
//! Renders the diagram natively as Rune vector shapes and text (`rune_kit::mermaid::try_drawing`)
//! inside a `rune_kit::Canvas` backed by `ZoomPan`, preserving crisp vector quality at high zoom
//! (up to 800%), supporting pointer drag/wheel/pinch and keyboard pan, zoom, fit, reset, source
//! toggle, copy, export, and restoring keyboard focus to the originating control on dismissal.

use rune::{El, Key, KeyEvent, LiveRegion, ScrollSpec, Tx, col, el, row, text};
use rune_kit::zoom_pan::{Canvas, ZOOM_STEP, ZoomPanView, decode_zoom_pan_key};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::chord::{Chord, Key as ModelKey, Modifiers};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::keys::{FocusedSurface, KeySurface};
use shaman_protocol::SessionReference;

use super::export::{EXPORT_CARD_PAD, EXPORT_CARD_RADIUS};
use super::{DiagramId, DiagramMeta, MermaidTarget, highlighted_source_card};
use crate::chords::{bare_chord, format_chord, is_mac_quit_or_close, matches};
use crate::composer::bare;
use crate::theme::Styles;
use crate::window::Window;

/// Element keys for the expanded Mermaid viewer modal and its controls.
pub(crate) const VIEWER_SCRIM_KEY: &str = "mermaid-viewer-scrim";
pub(crate) const VIEWER_LAYER_KEY: &str = "mermaid-viewer-layer";
pub(crate) const VIEWER_KEY: &str = "mermaid-viewer";
pub(crate) const VIEWER_TITLE_KEY: &str = "mermaid-viewer-title";
pub(crate) const VIEWER_CANVAS_KEY: &str = "mermaid-viewer-canvas";
pub(crate) const VIEWER_FIGURE_KEY: &str = "mermaid-viewer-figure";
pub(crate) const VIEWER_SOURCE_KEY: &str = "mermaid-viewer-source";
pub(crate) const VIEWER_TOGGLE_KEY: &str = "mermaid-viewer-toggle";
pub(crate) const VIEWER_COPY_SOURCE_KEY: &str = "mermaid-viewer-copy-source";
pub(crate) const VIEWER_COPY_IMAGE_KEY: &str = "mermaid-viewer-copy-image";
pub(crate) const VIEWER_SAVE_SVG_KEY: &str = "mermaid-viewer-save-svg";
pub(crate) const VIEWER_SAVE_PNG_KEY: &str = "mermaid-viewer-save-png";
pub(crate) const VIEWER_CLOSE_KEY: &str = "mermaid-viewer-close";
pub(crate) const VIEWER_ZOOM_OUT_KEY: &str = "mermaid-viewer-zoom-out";
pub(crate) const VIEWER_ZOOM_LEVEL_KEY: &str = "mermaid-viewer-zoom-level";
pub(crate) const VIEWER_ZOOM_IN_KEY: &str = "mermaid-viewer-zoom-in";
pub(crate) const VIEWER_FIT_KEY: &str = "mermaid-viewer-fit";
pub(crate) const VIEWER_RESET_KEY: &str = "mermaid-viewer-reset";
pub(crate) const VIEWER_STATUS_KEY: &str = "mermaid-viewer-status";

/// Minimum and maximum zoom scales in the expanded vector viewer.
pub(crate) const VIEWER_MIN_SCALE: f32 = 0.25;
pub(crate) const VIEWER_MAX_SCALE: f32 = 8.0;

/// Distance in viewport points panned per arrow key press inside the viewer.
const KEYBOARD_PAN_STEP: f32 = 48.0;

/// Window-scoped state of an open expanded Mermaid viewer.
#[derive(Clone, Debug)]
pub(crate) struct MermaidViewer {
    pub(crate) id: DiagramId,
    pub(crate) source: String,
    pub(crate) meta: DiagramMeta,
    pub(crate) show_source: bool,
    pub(crate) session: Option<SessionReference>,
    pub(crate) from_issues: bool,
    pub(crate) returns_to: Option<String>,
    pub(crate) returns_surface: FocusedSurface,
    pub(crate) canvas_size: [f32; 2],
    pub(crate) status: Option<String>,
}

impl MermaidViewer {
    pub(crate) fn target(&self) -> MermaidTarget {
        MermaidTarget {
            id: self.id.clone(),
            source: self.source.clone(),
            meta: self.meta.clone(),
            trigger_key: self.returns_to.clone(),
            renderable: true,
        }
    }
}

/// Pushes the expanded Mermaid viewer modal onto `layer` when open.
pub(crate) fn view(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if window.mermaid_viewer_stale() {
        return;
    }
    let Some(viewer) = window.mermaid.viewer.as_ref() else {
        return;
    };
    let k = &styles.kit;
    let c = &k.c;

    let accessible = viewer.meta.accessible_name();
    let heading_text = if viewer.show_source {
        format!("{accessible} · source")
    } else {
        accessible.clone()
    };
    let toggle_label = if viewer.show_source {
        "Show diagram"
    } else {
        "Show source"
    };

    let menu_target = viewer.target();

    let close_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));

    let header = row()
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            text(heading_text)
                .key(VIEWER_TITLE_KEY)
                .font(k.ty.ui_medium)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            row()
                .gap(4.0)
                .center_y()
                .flex_wrap()
                .child(viewer_action_button(
                    VIEWER_TOGGLE_KEY,
                    toggle_label,
                    format!("{toggle_label}, {accessible}"),
                    SemanticCommandId::DiagramSourceToggle,
                    k,
                ))
                .child(viewer_action_button(
                    VIEWER_COPY_SOURCE_KEY,
                    "Copy source",
                    format!("Copy source, {accessible}"),
                    SemanticCommandId::DiagramCopySource,
                    k,
                ))
                .child(viewer_action_button(
                    VIEWER_COPY_IMAGE_KEY,
                    "Copy image",
                    format!("Copy image, {accessible}"),
                    SemanticCommandId::DiagramCopyImage,
                    k,
                ))
                .child(viewer_action_button(
                    VIEWER_SAVE_SVG_KEY,
                    "Save as SVG",
                    format!("Save as SVG, {accessible}"),
                    SemanticCommandId::DiagramSaveSvg,
                    k,
                ))
                .child(viewer_action_button(
                    VIEWER_SAVE_PNG_KEY,
                    "Save as PNG",
                    format!("Save as PNG, {accessible}"),
                    SemanticCommandId::DiagramSavePng,
                    k,
                ))
                .child(
                    Button::new("Close")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .label_with(crate::chords::button_label_with_key("Close", close_hint))
                        .on_press(|window: &mut Window, tx: &mut Tx| {
                            window.run_command(SemanticCommandId::DiagramViewerClose, tx);
                        })
                        .build(k)
                        .key(VIEWER_CLOSE_KEY)
                        .press_on_return(),
                ),
        );

    let body = if viewer.show_source {
        col()
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .padding(16.0)
            .scroll(ScrollSpec::default())
            .on_secondary_press(move |window: &mut Window, press, tx| {
                window.open_mermaid_context_menu(press, menu_target.clone(), true, tx);
            })
            .child(highlighted_source_card(
                &viewer.source,
                VIEWER_SOURCE_KEY,
                &accessible,
                None,
                &styles.syntax,
                k,
            ))
    } else {
        let layout_width = window.viewport[0].max(960.0);
        match rune_kit::mermaid::try_drawing(&viewer.source, &styles.markdown, layout_width) {
            Ok(drawing) => {
                let content_w = drawing.size[0].max(1.0);
                let content_h = drawing.size[1].max(1.0);
                let card_w = content_w + 2.0 * EXPORT_CARD_PAD;
                let card_h = content_h + 2.0 * EXPORT_CARD_PAD;
                // `drawing.el` already carries `role("figure")` and `description(src.trim())`
                // from `rune_kit::mermaid::try_drawing`; refine its accessible label without
                // nesting a duplicate `figure` wrapper.
                let figure = drawing
                    .el
                    .key(VIEWER_FIGURE_KEY)
                    .label(accessible.clone())
                    .size(content_w, content_h);
                let card = el()
                    .w(card_w)
                    .h(card_h)
                    .padding(EXPORT_CARD_PAD)
                    .radius(EXPORT_CARD_RADIUS)
                    .fill(drawing.surface)
                    .border(0.5, drawing.surface_border)
                    .border_layout()
                    .child(figure);

                let canvas_size = [
                    viewer.canvas_size[0].max(1.0),
                    viewer.canvas_size[1].max(1.0),
                ];
                let canvas = Canvas::new(
                    |window: &mut Window| &mut window.mermaid.viewer_zoom,
                    [card_w, card_h],
                    card,
                )
                .key(VIEWER_CANVAS_KEY)
                .label(accessible.clone())
                .padding(24.0)
                .min_scale(VIEWER_MIN_SCALE)
                .max_scale(VIEWER_MAX_SCALE)
                .grows(false)
                .build(&window.mermaid.viewer_zoom, canvas_size);

                col()
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .min_h(0.0)
                    .fill(c.bg_base)
                    .on_layout(|window: &mut Window, rect| {
                        window.mermaid.set_viewer_canvas_size([rect[2], rect[3]]);
                    })
                    .on_secondary_press(move |window: &mut Window, press, tx| {
                        window.open_mermaid_context_menu(press, menu_target.clone(), true, tx);
                    })
                    .child(canvas)
            }
            Err(err) => col()
                .w_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .padding(16.0)
                .scroll(ScrollSpec::default())
                .on_secondary_press(move |window: &mut Window, press, tx| {
                    window.open_mermaid_context_menu(press, menu_target.clone(), true, tx);
                })
                .child(highlighted_source_card(
                    &viewer.source,
                    VIEWER_SOURCE_KEY,
                    &accessible,
                    Some(&super::short_reason(&err)),
                    &styles.syntax,
                    k,
                )),
        }
    };

    let zoom_pct = (window.mermaid.viewer_zoom.scale() * 100.0)
        .round()
        .max(1.0) as u32;
    let status_el = viewer.status.as_ref().map(|msg| {
        text(msg.clone())
            .key(VIEWER_STATUS_KEY)
            .role("status")
            .live_region(LiveRegion::Off)
            .label(msg.clone())
            .font(k.ty.small)
            .color(c.text_muted)
            .truncate()
            .min_w(0.0)
    });

    let footer_controls = (!viewer.show_source).then(|| {
        row()
            .gap(4.0)
            .center_y()
            .child(viewer_action_button(
                VIEWER_ZOOM_OUT_KEY,
                "−",
                "Zoom out".to_owned(),
                SemanticCommandId::DiagramViewerZoomOut,
                k,
            ))
            .child(
                text(format!("{zoom_pct}%"))
                    .key(VIEWER_ZOOM_LEVEL_KEY)
                    .role("status")
                    .label(format!("Zoom {zoom_pct}%"))
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .px(6.0),
            )
            .child(viewer_action_button(
                VIEWER_ZOOM_IN_KEY,
                "+",
                "Zoom in".to_owned(),
                SemanticCommandId::DiagramViewerZoomIn,
                k,
            ))
            .child(viewer_action_button(
                VIEWER_FIT_KEY,
                "Fit",
                "Fit to view".to_owned(),
                SemanticCommandId::DiagramViewerFit,
                k,
            ))
            .child(viewer_action_button(
                VIEWER_RESET_KEY,
                "Reset",
                "Reset zoom".to_owned(),
                SemanticCommandId::DiagramViewerReset,
                k,
            ))
    });

    let footer = row()
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .justify_between()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(row().min_w(0.0).children(status_el))
        .children(footer_controls);

    let panel = k
        .elevate(
            col()
                .key(VIEWER_KEY)
                .role("dialog")
                .label(accessible)
                .w_full()
                .h_full()
                .min_w(0.0)
                .min_h(0.0)
                .radius(k.radius.xl)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(header)
                .child(body)
                .child(footer)
                .token_motion(k.motion.overlay),
            &k.elevation.overlay,
        )
        .modal_tx(true, Window::close_mermaid_viewer)
        .modal_click_outside(true)
        .on_key_preview(handle_viewer_key);

    layer.push(
        el().key(VIEWER_SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .token_motion(k.motion.overlay)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key(VIEWER_LAYER_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            // Clear the window's top chrome band (`BAND` = 48 pt) so native caption buttons on
            // Windows and traffic lights on macOS never cover the viewer's header controls.
            .pt(crate::window::BAND)
            .px(24.0)
            .pb(24.0)
            .center()
            .child(panel),
    );
}

fn viewer_action_button(
    key: &'static str,
    visible: &'static str,
    accessible: String,
    command: SemanticCommandId,
    kit: &Kit,
) -> El {
    Button::new(accessible)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label_with(move |font, ink| text(visible).font(font).color(ink))
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            window.run_command(command, tx);
        })
        .build(kit)
        .key(key)
        .press_on_return()
        .preserve_focus_on_press(true)
}

fn handle_viewer_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if is_mac_quit_or_close(window.platform, ev) {
        if !tx.key_repeat() {
            window.quit(tx);
        }
        return true;
    }

    let Some(viewer) = window.mermaid.viewer.as_ref() else {
        return false;
    };
    let show_source = viewer.show_source;

    if bare(ev.mods) && ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.run_command(SemanticCommandId::DiagramViewerClose, tx);
        }
        return true;
    }

    // Export chords work in both diagram and source modes inside the viewer.
    if matches(
        window.platform,
        ev,
        Chord::new(ModelKey::Char('s'), Modifiers::PRIMARY | Modifiers::SHIFT),
    ) {
        if !tx.key_repeat() {
            window.run_command(SemanticCommandId::DiagramSavePng, tx);
        }
        return true;
    }
    if matches(window.platform, ev, Chord::primary('s')) {
        if !tx.key_repeat() {
            window.run_command(SemanticCommandId::DiagramSaveSvg, tx);
        }
        return true;
    }

    // Single-letter action equivalents inside the viewer.
    if bare(ev.mods)
        && let Key::Text(ch) = &ev.key
    {
        let command = match ch.as_str() {
            "s" | "S" => Some(SemanticCommandId::DiagramSourceToggle),
            "c" | "C" if tx.text_selection().is_none() => {
                Some(SemanticCommandId::DiagramCopySource)
            }
            "i" | "I" => Some(SemanticCommandId::DiagramCopyImage),
            "v" | "V" => Some(SemanticCommandId::DiagramSaveSvg),
            "p" | "P" => Some(SemanticCommandId::DiagramSavePng),
            _ => None,
        };
        if let Some(command) = command {
            if !tx.key_repeat() {
                window.run_command(command, tx);
            }
            return true;
        }
    }

    if show_source {
        return false;
    }

    // Zoom, fit, reset, and keyboard pan in diagram mode.
    if let Some(action) = decode_zoom_pan_key(ev) {
        let command = match action {
            rune_kit::zoom_pan::ZoomPanKeyAction::ZoomIn => SemanticCommandId::DiagramViewerZoomIn,
            rune_kit::zoom_pan::ZoomPanKeyAction::ZoomOut => {
                SemanticCommandId::DiagramViewerZoomOut
            }
            rune_kit::zoom_pan::ZoomPanKeyAction::Fit => SemanticCommandId::DiagramViewerFit,
        };
        window.run_command(command, tx);
        return true;
    }

    if bare(ev.mods) {
        match &ev.key {
            Key::Text(ch) if ch == "f" || ch == "F" => {
                window.run_command(SemanticCommandId::DiagramViewerFit, tx);
                return true;
            }
            Key::Text(ch) if ch == "1" || ch == "r" || ch == "R" => {
                window.run_command(SemanticCommandId::DiagramViewerReset, tx);
                return true;
            }
            Key::Left => {
                window.mermaid_viewer_pan([KEYBOARD_PAN_STEP, 0.0], tx);
                return true;
            }
            Key::Right => {
                window.mermaid_viewer_pan([-KEYBOARD_PAN_STEP, 0.0], tx);
                return true;
            }
            Key::Up => {
                window.mermaid_viewer_pan([0.0, KEYBOARD_PAN_STEP], tx);
                return true;
            }
            Key::Down => {
                window.mermaid_viewer_pan([0.0, -KEYBOARD_PAN_STEP], tx);
                return true;
            }
            _ => {}
        }
    }
    if matches(window.platform, ev, Chord::primary('1')) {
        window.run_command(SemanticCommandId::DiagramViewerReset, tx);
        return true;
    }

    false
}

impl Window {
    /// Whether the expanded Mermaid viewer modal currently stands open.
    pub(crate) fn mermaid_viewer_open(&self) -> bool {
        self.mermaid.viewer.is_some()
    }

    /// Whether the open Mermaid viewer belongs to a Session or Issues view that is no longer active.
    pub(crate) fn mermaid_viewer_stale(&self) -> bool {
        let Some(viewer) = self.mermaid.viewer.as_ref() else {
            return false;
        };
        if viewer.from_issues {
            !self.issues_open()
        } else if let Some(opened_session) = viewer.session.as_ref() {
            self.model.open().reference() != Some(opened_session)
        } else {
            false
        }
    }

    /// Frame poll for the expanded Mermaid viewer: dismisses the viewer if the open Session or
    /// Issues browser moved away so it never lingers over another Session or restores stale focus.
    pub(crate) fn poll_mermaid_viewer(&mut self, tx: &mut Tx) -> bool {
        if !self.mermaid_viewer_stale() {
            return false;
        }
        self.mermaid.close_viewer_quietly();
        if !self.overlay_open() {
            self.focus_main_foot(tx);
        }
        true
    }

    /// Opens the expanded vector viewer for `target`, remembering the previously focused element
    /// and surface so dismissal restores focus cleanly.
    pub(crate) fn open_mermaid_viewer(&mut self, target: MermaidTarget, tx: &mut Tx) {
        if !target.renderable {
            return;
        }
        let returns_to = tx.focused().map(str::to_owned).or(target.trigger_key);
        let returns_surface = self.model.focused_surface();
        let from_issues = self.issues_open();
        let session = if from_issues {
            None
        } else {
            self.model.open().reference().cloned()
        };
        self.leave_aside();
        self.composer.focused = false;
        self.sidebar.search.focused = false;

        let init_canvas = [
            (self.viewport[0] - 48.0).max(320.0),
            (self.viewport[1] - (crate::window::BAND + 116.0)).max(240.0),
        ];
        self.mermaid.viewer_zoom.fit(tx);
        self.mermaid.viewer = Some(MermaidViewer {
            id: target.id,
            source: target.source,
            meta: target.meta,
            show_source: false,
            session,
            from_issues,
            returns_to,
            returns_surface,
            canvas_size: init_canvas,
            status: None,
        });
        tx.focus_when_shown(VIEWER_CANVAS_KEY, false);
    }

    /// Closes the expanded Mermaid viewer and returns focus to the element that held focus before
    /// the viewer opened.
    pub(crate) fn close_mermaid_viewer(&mut self, tx: &mut Tx) {
        let Some(viewer) = self.mermaid.viewer.take() else {
            return;
        };
        self.mermaid.viewer_zoom.fit(tx);
        let show_ring = tx.by_keys();
        if let Some(key) = viewer.returns_to {
            if key == "composer" {
                self.set_model_focus(FocusedSurface::Main);
                self.composer.focused = true;
                self.synced_surface = Some(self.model.key_surface());
                tx.focus_when_shown("composer", false);
            } else {
                if viewer.returns_surface == FocusedSurface::Transcript {
                    self.set_model_focus(FocusedSurface::Transcript);
                    if let Some(session) = self.model.open().reference().cloned() {
                        self.transcript_focus.note_focused(session, key.clone());
                    }
                    self.synced_surface = Some(KeySurface::Transcript);
                }
                tx.focus_when_shown(key, show_ring);
            }
        } else if !self.overlay_open() {
            self.focus_main_foot(tx);
        }
    }

    /// Steps zoom in by √2 about the viewer canvas centre.
    pub(crate) fn mermaid_viewer_zoom_in(&mut self, tx: &mut Tx) {
        self.mermaid.viewer_zoom.zoom_by(ZOOM_STEP, tx);
    }

    /// Steps zoom out by 1/√2 about the viewer canvas centre.
    pub(crate) fn mermaid_viewer_zoom_out(&mut self, tx: &mut Tx) {
        self.mermaid.viewer_zoom.zoom_by(1.0 / ZOOM_STEP, tx);
    }

    /// Fits the expanded diagram to the viewer canvas and re-enables automatic fit on resize.
    pub(crate) fn mermaid_viewer_fit(&mut self, tx: &mut Tx) {
        self.mermaid.viewer_zoom.fit(tx);
    }

    /// Resets zoom to 100% (actual size) and centres the diagram in the viewer canvas.
    pub(crate) fn mermaid_viewer_reset(&mut self, tx: &mut Tx) {
        self.mermaid.viewer_zoom.set_view(
            ZoomPanView::Held {
                scale: 1.0,
                pan: [0.0, 0.0],
            },
            tx,
        );
    }

    /// Pans the expanded diagram by `delta` viewport points (clamped to bounded content limits).
    pub(crate) fn mermaid_viewer_pan(&mut self, delta: [f32; 2], tx: &mut Tx) {
        self.mermaid.viewer_zoom.pan_by(delta, tx);
    }

    /// Records brief status feedback in the open viewer (and announces it to assistive technology).
    pub(crate) fn set_mermaid_viewer_status(
        &mut self,
        status: impl Into<String>,
        live: LiveRegion,
        tx: &mut Tx,
    ) {
        let message = status.into();
        if let Some(viewer) = self.mermaid.viewer.as_mut() {
            viewer.status = Some(message.clone());
        }
        tx.announce(message, live);
    }
}
