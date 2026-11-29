//! The menu a secondary press opens on a Session's row: Open, then Settle or Unsettle as the row's Session stands.
//! Rename, Choose icon and Delete join it with their dialogs (#884); all four are disabled where they stand when the
//! row's Remote is Unreachable (while Open stays enabled so the reader can open the waiting view). No entry opens a
//! second window.
//!
//! A secondary press on an `[unreachable]` Remote row opens its own menu offering `"Copy login command"` when a Relay
//! needs a login, or `"Try again"` otherwise.

use rune::{El, PointerPress, Tx};
use rune_kit::{Kit, MenuItem, context_menu};
use shaman_client_model::sidebar::words;

use super::is_origin_unreachable;
use crate::unreachable::{COPY_LOGIN_COMMAND, TRY_AGAIN, TRYING};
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
        // Every mutating row action (Settle, and Rename / Choose icon / Delete in #884) is disabled where it stands
        // when the row belongs to an Unreachable Remote.
        let remote_unreachable = is_origin_unreachable(window, &menu.session.origin);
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
                .disabled(remote_unreachable)
                .on_select(move |window: &mut Window| {
                    window.settle_session(settle.clone(), settled);
                }),
            );
    }
    let with_row_menu = built.build(kit, layer).w_full().grow(1.0).min_h(0.0);

    let unreachable_menu = window.sidebar.unreachable_menu.as_ref();
    let unreachable_point = unreachable_menu.map(|menu| PointerPress {
        x: menu.at.0,
        y: menu.at.1,
    });
    let mut unreachable_built = context_menu("unreachable-menu", with_row_menu, unreachable_point)
        .label("Remote")
        .min_width(200.0)
        .on_close_tx(|window: &mut Window, _| window.sidebar.unreachable_menu = None);
    if let Some(menu) = unreachable_menu {
        if let Some(relay) = window
            .model
            .connection()
            .relay_login_needed(&menu.origin)
            .map(str::to_owned)
        {
            unreachable_built = unreachable_built.item(
                MenuItem::new(COPY_LOGIN_COMMAND)
                    .key("unreachable-menu-copy-login")
                    .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                        window.sidebar.unreachable_menu = None;
                        window.copy_relay_login_command(tx, &relay);
                    }),
            );
        } else {
            let retrying = window.model.is_origin_retrying(&menu.origin);
            let origin = menu.origin.clone();
            unreachable_built = unreachable_built.item(
                MenuItem::new(if retrying { TRYING } else { TRY_AGAIN })
                    .key("unreachable-menu-retry")
                    .disabled(retrying)
                    .on_select(move |window: &mut Window| {
                        window.retry_unreachable_origin(origin.clone());
                    }),
            );
        }
    }
    unreachable_built
        .build(kit, layer)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
}
