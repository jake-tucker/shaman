//! The Working Indicator and Latest share one line at the foot of the Transcript.
use rune::{Align, Color, El, ScrollSpec, Side, col, el, row};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use super::{COLUMN, INSET, IndicatorLine, LATEST, MARKER_HEIGHT, nav};
use crate::chords::{button_label_with_key, format_chord};
use crate::window::Window;

const ROWS: &str = "rows";
const LATEST_LABEL: &str = "Latest ↓";

/// Reserve room for the state, clock and Latest before adding the shortcut.
/// Subagents takes another small button's width when present.
const MIN_WIDTH_WITH_SHORTCUT: f32 = 360.0;
const SUBAGENTS_WIDTH: f32 = 120.0;

/// Which viewport is away from the bottom, and how much room it has for Latest.
#[derive(Default)]
pub(crate) struct Foot {
    reading_back: Option<String>,
    column_width: f32,
    /// Open a long scene at its first row so even a single-frame picture shows Latest.
    #[cfg(any(debug_assertions, test))]
    preview_reading_back: bool,
}

/// Start a scene scrolled back, including the first frame before Rune reports its position.
#[cfg(any(debug_assertions, test))]
pub(crate) fn preview_reading_back(window: &mut Window) {
    window.transcript_foot.preview_reading_back = true;
    window.transcript_foot.reading_back = window.model.open().reference().map(super::viewport_key);
}

/// The viewport key before the Server has given the Session its own.
pub(crate) const PROVISIONAL: &str = "provisional";

/// Only the Working Indicator reserves space. Latest alone covers the bottom edge until
/// the reader catches up, so its appearance never changes the distance left to scroll.
pub(crate) fn view(
    window: &Window,
    viewport: &str,
    rows: El,
    indicator: Option<IndicatorLine>,
    kit: &Kit,
) -> El {
    let rows = rows
        .key(ROWS)
        .w_full()
        .max_w(COLUMN)
        .min_w(0.0)
        .pb(if indicator.is_some() {
            MARKER_HEIGHT
        } else {
            0.0
        });
    let latest = latest(window, viewport, indicator.as_ref(), kit);
    let scroller = scroll(window, viewport);
    #[cfg(any(debug_assertions, test))]
    let scroller = if window.transcript_foot.preview_reading_back {
        scroller.scroll(ScrollSpec::default())
    } else {
        scroller
    };
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(scroller.child(rows))
        .children(line(
            viewport,
            indicator.map(|i| i.row),
            latest,
            kit.c.bg_base,
        ))
}

fn scroll(window: &Window, viewport: &str) -> El {
    let key = viewport.to_owned();
    let visual_scroll = window.visuals.transcript_scroll_observer();
    col()
        .key(viewport.to_owned())
        .role("none")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .px(INSET)
        .items_center()
        .scroll(ScrollSpec::stick_bottom())
        // Leave a revealed keyboard stop clear of the line covering the bottom edge.
        .scroll_margin(MARKER_HEIGHT)
        .on_scroll_offset(move |pos| {
            visual_scroll.set((f64::from(pos.offset[1]), f64::from(pos.max[1])));
        })
        .on_layout(|window: &mut Window, [_, _, width, _]| {
            window.transcript_foot.column_width = (width - 2.0 * INSET).min(COLUMN);
        })
        .on_at_bottom_if(move |window: &mut Window, at| {
            let away = (!at).then(|| key.clone());
            if away == window.transcript_foot.reading_back {
                return false;
            }
            window.transcript_foot.reading_back = away;
            true
        })
}

fn line(viewport: &str, indicator: Option<El>, latest: Option<El>, backdrop: Color) -> Option<El> {
    if indicator.is_none() && latest.is_none() {
        return None;
    }
    let content = row()
        .role("none")
        .w_full()
        .max_w(COLUMN)
        .min_w(0.0)
        .h(MARKER_HEIGHT)
        .fill(backdrop)
        .center_y()
        .child(indicator.unwrap_or_else(el).grow(1.0))
        .children(latest);
    // A side anchor clamps its vertical alignment to the viewport on every drawn frame.
    // At full width it fills the viewport horizontally. Its bottom therefore follows the
    // growth stack's animated bottom exactly until it reaches the composer, in either direction.
    Some(
        col()
            .key("transcript-foot")
            .role("none")
            .wheel_scrolls(viewport)
            .w_full()
            .px(INSET)
            .items_center()
            .anchored(ROWS, Side::Left, Align::End, 0.0)
            .anchored_in(viewport)
            .anchored_margin(0.0)
            .child(content),
    )
}

fn latest(
    window: &Window,
    viewport: &str,
    indicator: Option<&IndicatorLine>,
    kit: &Kit,
) -> Option<El> {
    if window.transcript_foot.reading_back.as_deref() != Some(viewport) {
        return None;
    }
    let hint = format_chord(window.platform, nav::follow_chord(window.platform));
    let button = Button::new("Latest").shortcut(hint.clone());
    let hide_shortcut = indicator.is_some_and(|line| {
        let actions = if line.has_subagents {
            SUBAGENTS_WIDTH
        } else {
            0.0
        };
        window.transcript_foot.column_width - actions < MIN_WIDTH_WITH_SHORTCUT
    });
    let button = if hide_shortcut {
        button.label_with(|font, ink| rune::text(LATEST_LABEL).font(font).color(ink))
    } else {
        button.label_with(button_label_with_key(LATEST_LABEL, hint))
    };
    Some(
        button
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(Window::follow_latest)
            .build(kit)
            .key(LATEST)
            .tab_index(-1)
            .preserve_focus_on_press(true),
    )
}
