//! The menu a secondary press opens on a Session's row: Open, then Settle or Unsettle as the row's Session stands.
//! Rename, Choose icon and Delete join it with their dialogs; until then a row the Client could not read, which would
//! offer Delete alone, offers nothing and opens no menu. No entry opens a second window.

use rune::{El, PointerPress};
use rune_kit::{Kit, MenuItem, context_menu};
use shaman_client_model::sidebar::words;

use crate::window::Window;

/// The list of rows, as the trigger of the menu a secondary press on a row opens over it.
pub(super) fn rows(window: &Window, list: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let menu = window.sidebar.menu.as_ref();
    let point = menu.map(|menu| PointerPress {
        x: menu.at.0,
        y: menu.at.1,
    });
    let mut built = context_menu("row-menu", list, point)
        .label("Session")
        .min_width(200.0)
        // The menu dismissed, by Escape or a press outside it; the window's own close is nothing of this.
        .on_close_tx(|window: &mut Window, _| window.sidebar.menu = None);
    if let Some(menu) = menu {
        let open = menu.session.clone();
        let settle = menu.session.clone();
        let settled = !menu.settled;
        built = built
            .item(MenuItem::new(words::OPEN).key("row-menu-open").on_select(
                move |window: &mut Window| {
                    window.sidebar.menu = None;
                    window.panes.sidebar.end_peek();
                    window.sidebar.search.focused = false;
                    window.open_session(open.clone());
                },
            ))
            .separator()
            .item(
                MenuItem::new(if menu.settled {
                    words::UNSETTLE
                } else {
                    words::SETTLE
                })
                .key("row-menu-settle")
                .on_select(move |window: &mut Window| {
                    window.settle_session(settle.clone(), settled);
                }),
            );
    }
    built.build(kit, layer).w_full().grow(1.0).min_h(0.0)
}
