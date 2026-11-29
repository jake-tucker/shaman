//! The Sidebar's head: the search box by Title, and under it the selector naming what the Sidebar answers for —
//! Everywhere, all workspaces, or one Workspace — with the new-Session affordance beside it.

use rune::{El, col, row, text};
use rune_kit::{IconButton, IconButtonVariant, Kit, Menu, MenuItem, TextInput};
use shaman_client_model::sidebar::SidebarListingScope;

use super::scope_label;
use crate::icons;
use crate::window::Window;

/// What the search box says while it is empty, and what a screen reader calls it.
pub(crate) const SEARCH_PLACEHOLDER: &str = "Search by title";
const SEARCH_LABEL: &str = "Search sessions by title";

/// What the new-Session affordance is called.
pub(crate) const NEW_SESSION: &str = "New session";

/// The key of the selector's entry for `scope`.
pub(crate) fn scope_key(scope: &SidebarListingScope) -> String {
    match scope {
        SidebarListingScope::Everywhere => "scope-everywhere".to_owned(),
        SidebarListingScope::AllWorkspaces => "scope-all-workspaces".to_owned(),
        SidebarListingScope::Workspace(workspace) => format!("scope-{}", workspace.id.0),
    }
}

/// The head: the search box, then the selector and the affordance beside it.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let search = TextInput::new(&window.sidebar.search)
        .label(SEARCH_LABEL)
        .placeholder(SEARCH_PLACEHOLDER)
        .width(None)
        .leading_icon(kit.glyph.search)
        .on_edit(|window: &mut Window| &mut window.sidebar.search)
        .build(kit)
        .key("sidebar-search");
    let new = IconButton::new(&rune_kit::glyphs::PLUS)
        .variant(IconButtonVariant::GhostMuted)
        .label(NEW_SESSION)
        .help(NEW_SESSION)
        .on_press(|window: &mut Window| window.leave_session())
        .build(kit)
        .key("new-session");
    col()
        .key("sidebar-head")
        .w_full()
        .px(10.0)
        .pb(8.0)
        .gap(8.0)
        .child(search)
        .child(
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(selector(window, kit, layer)),
                )
                .child(new),
        )
}

/// The selector: what the Sidebar answers for, which opens a menu of every scope it may answer for.
fn selector(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let c = &kit.c;
    let listed = window.model.sidebar();
    let chosen = listed.scope();
    let glyph = match chosen {
        SidebarListingScope::Workspace(workspace) => workspace
            .icon
            .as_deref()
            .and_then(shaman_icons::glyph)
            .unwrap_or(shaman_icons::FOLDER),
        SidebarListingScope::Everywhere | SidebarListingScope::AllWorkspaces => {
            shaman_icons::FOLDER
        }
    };
    let label = scope_label(window, chosen);
    let trigger = kit
        .interactive(
            row()
                .key("sidebar-scope")
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(kit.radius.md)
                .border(1.0, c.border_base)
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::glyph(glyph, 13.0, c.icon_base))
                        .child(
                            text(label.clone())
                                .key("sidebar-scope-label")
                                .font(kit.ty.ui_medium)
                                .color(c.text_base)
                                .truncate(),
                        ),
                )
                .child(rune::icon(kit.glyph.chevron_down, 14.0).color(c.icon_muted)),
        )
        .role("button")
        .label(format!("Sessions in {label}"))
        .expanded(window.sidebar.choosing_scope)
        .on_press(|window: &mut Window| {
            window.sidebar.choosing_scope = !window.sidebar.choosing_scope;
        });
    let mut menu = Menu::new("scope-menu")
        .label("Sidebar scope")
        .trigger(trigger)
        .open(window.sidebar.choosing_scope)
        .min_width(220.0)
        // The menu dismissed, by Escape or a press outside it; the window's own close is nothing of this.
        .on_close_tx(|window: &mut Window, _| window.sidebar.choosing_scope = false);
    for scope in listed.scopes() {
        let is_chosen = scope == *chosen;
        let label = scope_label(window, &scope);
        let key = scope_key(&scope);
        menu = menu.item(
            MenuItem::new(label)
                .key(key)
                .checked(is_chosen)
                .on_select(move |window: &mut Window| window.choose_scope(scope.clone())),
        );
    }
    menu.build(kit, layer).w_full()
}
