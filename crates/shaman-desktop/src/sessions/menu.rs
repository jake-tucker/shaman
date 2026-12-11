//! The menu a secondary press opens on a Session's row: Open, then Settle or Unsettle, Rename, Choose icon, and
//! Delete. An unreadable row's menu offers Delete alone. All four mutating items (Settle, Rename, Choose icon, Delete)
//! are disabled where they stand when the row's Remote lets this side only read, which Delete says, or is Unreachable (while Open stays enabled so the reader can open
//! the waiting view), and Delete is dimmed with its reason on a Working Session (or Subagent). No entry opens a second
//! window.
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
        .min_width(220.0)
        // The menu dismissed, by Escape or a press outside it; the window's own close is nothing of this.
        .on_close_tx(|window: &mut Window, _| window.sidebar.menu = None);
    if let Some(menu) = menu {
        let origin = &menu.session.origin;
        let remote_unreachable = is_origin_unreachable(window, origin);
        let read_only = window.model.access_on(origin).why_not_operated();
        let changes_nothing = remote_unreachable || read_only.is_some();
        let delete_refusal = window.model.delete_session_refusal(&menu.session);
        let delete_disabled = remote_unreachable || delete_refusal.is_some();
        let delete_session = menu.session.clone();
        let mut delete_item = MenuItem::new(words::DELETE)
            .key("row-menu-delete")
            .danger(true)
            .disabled(delete_disabled);
        if let Some(reason) = delete_refusal {
            delete_item = delete_item.description(reason);
        } else if !remote_unreachable {
            delete_item = delete_item.on_select(move |window: &mut Window| {
                window.sidebar.menu = None;
                window.open_delete_dialog(delete_session.clone());
            });
        }

        if menu.unreadable {
            built = built.item(delete_item);
        } else {
            let open = menu.session.clone();
            let settle = menu.session.clone();
            let rename = menu.session.clone();
            let icon = menu.session.clone();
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
                    .disabled(changes_nothing)
                    .on_select(move |window: &mut Window| {
                        window.settle_session(settle.clone(), settled);
                    }),
                )
                .item(
                    MenuItem::new(words::RENAME)
                        .key("row-menu-rename")
                        .disabled(changes_nothing)
                        .on_select(move |window: &mut Window| {
                            window.sidebar.menu = None;
                            window.open_rename_dialog(rename.clone(), None);
                        }),
                )
                .item(
                    MenuItem::new(words::CHOOSE_ICON)
                        .key("row-menu-icon")
                        .disabled(changes_nothing)
                        .on_select(move |window: &mut Window| {
                            window.sidebar.menu = None;
                            window.open_session_icon_picker(icon.clone());
                        }),
                )
                .separator()
                .item(delete_item);
        }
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
