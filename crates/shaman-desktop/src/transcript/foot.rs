//! The Working Indicator and Latest share one line at the foot of the Transcript.
use rune::{Align, Color, El, KeyEvent, ScrollSpec, Side, Tx, col, el, row};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::chord::{Chord, Key, Modifiers};

use super::{COLUMN, INSET, MARKER_HEIGHT};
use crate::chords::{button_label_with_key, format_chord};
use crate::platform::Platform;
use crate::window::Window;

/// Leave room for "Waiting for subagents", elapsed time and both buttons before
/// printing the shortcut beside Latest. Measured inside the column's two insets.
const WITH_SHORTCUT: f32 = 480.0;

#[derive(Default)]
pub(crate) struct Foot {
    reading_back: Option<String>,
    narrow: bool,
}

pub(crate) const PROVISIONAL: &str = "provisional";

/// Only the Working Indicator reserves space. Latest alone covers the bottom edge until
/// the reader catches up, so its appearance never changes the distance left to scroll.
pub(crate) fn view(
    window: &Window,
    viewport: &str,
    rows_key: &str,
    rows: El,
    indicator: Option<El>,
    kit: &Kit,
) -> El {
    let rows = rows
        .key(rows_key.to_owned())
        .w_full()
        .max_w(COLUMN)
        .min_w(0.0)
        .pb(if indicator.is_some() {
            MARKER_HEIGHT
        } else {
            0.0
        });
    let latest = latest(window, viewport, indicator.is_some(), kit);
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .child(scroll(viewport).child(rows))
        .children(line(viewport, rows_key, indicator, latest, kit.c.bg_base))
}

fn scroll(viewport: &str) -> El {
    let key = viewport.to_owned();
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
        .on_layout(|window: &mut Window, [_, _, width, _]| {
            window.transcript_foot.narrow = width - 2.0 * INSET < WITH_SHORTCUT;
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

fn line(
    viewport: &str,
    rows: &str,
    indicator: Option<El>,
    latest: Option<El>,
    backdrop: Color,
) -> Option<El> {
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
            .anchored(rows, Side::Left, Align::End, 0.0)
            .anchored_in(viewport)
            .anchored_margin(0.0)
            .child(content),
    )
}

fn follow_chord(platform: Platform) -> Chord {
    match platform {
        Platform::Mac => Chord::new(Key::Down, Modifiers::PRIMARY),
        Platform::Windows | Platform::Linux => Chord::new(Key::End, Modifiers::CONTROL),
    }
}

pub(crate) fn follow_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !crate::chords::matches(window.platform, ev, follow_chord(window.platform)) {
        return false;
    }
    window.follow_latest(tx);
    true
}

fn latest(window: &Window, viewport: &str, working: bool, kit: &Kit) -> Option<El> {
    if window.transcript_foot.reading_back.as_deref() != Some(viewport) {
        return None;
    }
    let hint = format_chord(window.platform, follow_chord(window.platform));
    let button = Button::new("Latest").shortcut(hint.clone());
    let button = if working && window.transcript_foot.narrow {
        button.label_with(|font, ink| rune::text("Latest ↓").font(font).color(ink))
    } else {
        button.label_with(button_label_with_key("Latest ↓", hint))
    };
    Some(
        button
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(Window::follow_latest)
            .build(kit)
            .key("transcript-latest")
            .tab_index(-1)
            .preserve_focus_on_press(true),
    )
}
