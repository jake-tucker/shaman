//! The master-detail two tabs of the settings sheet share, Providers and Integrations: a list of `244 pt` with its
//! actions pinned beneath, beside the detail of what it selects, or over it where the sheet is narrower than
//! [`TWO_COLUMN_FLOOR`]. Each pane scrolls on its own.

use rune::{El, ScrollSpec, col, row};
use rune_kit::Kit;

/// Sheet width below which the list stacks over the detail.
pub(crate) const TWO_COLUMN_FLOOR: f32 = 560.0;

/// The list pane's width beside the detail.
pub(crate) const LIST_PANE_WIDTH: f32 = 244.0;

/// The list's height where it stacks over the detail.
const STACKED_LIST_HEIGHT: f32 = 200.0;

/// The sizes a master-detail tab is laid out at.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    /// The height between the header and the footer, or the sheet's foot where the tab has none.
    pub(crate) body_height: f32,
    /// Whether the list stacks over the detail.
    pub(crate) narrow: bool,
}

/// The element keys of a master-detail's parts.
pub(crate) struct SplitKeys {
    pub(crate) frame: &'static str,
    pub(crate) list_pane: &'static str,
    /// The list's viewport.
    pub(crate) list: &'static str,
    /// The detail's viewport.
    pub(crate) detail: &'static str,
}

/// The master-detail of `list`, its `actions` pinned beneath it at `actions_height`, and `detail`.
pub(crate) fn split(
    keys: SplitKeys,
    geometry: Geometry,
    list: Vec<El>,
    (actions, actions_height): (El, f32),
    detail: El,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let list_height = if geometry.narrow {
        STACKED_LIST_HEIGHT.min(geometry.body_height * 0.45)
    } else {
        geometry.body_height
    };
    let detail_height = if geometry.narrow {
        (geometry.body_height - list_height).max(0.0)
    } else {
        geometry.body_height
    };

    let mut list_scroll = col()
        .key(keys.list)
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        // A grown viewport's own bound: a `max_h` alone collapses it to 0 pt in Rune.
        .h((list_height - actions_height).max(0.0))
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for part in list {
        list_scroll = list_scroll.child(part);
    }

    let list_pane = col()
        .key(keys.list_pane)
        .fill(c.layer_01)
        .min_w(0.0)
        .h(list_height)
        .child(list_scroll)
        .child(actions);
    let (frame, list_pane) = if geometry.narrow {
        (
            col().w_full(),
            list_pane
                .w_full()
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base),
        )
    } else {
        (
            row().w_full(),
            list_pane
                .w(LIST_PANE_WIDTH)
                .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base),
        )
    };

    let detail = col()
        .key(keys.detail)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h(detail_height)
        .fill(c.bg_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(detail);

    frame
        .key(keys.frame)
        .h(geometry.body_height)
        .min_h(0.0)
        .child(list_pane)
        .child(detail)
}
