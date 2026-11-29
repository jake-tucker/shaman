//! The Sidebar's head: the search box by Title, and under it the selector naming what the Sidebar answers for —
//! Everywhere, all workspaces, or one Workspace — and turning the Outlook ("Look into" this machine and every paired
//! Remote), with the new-Session affordance beside it.

use rune::{El, col, row, text};
use rune_kit::{IconButton, IconButtonVariant, Kit, Menu, MenuItem, TextInput};
use shaman_client_model::sidebar::SidebarListingScope;
use shaman_protocol::{Outlook, Remote, RemoteStatus};

use super::{is_origin_unreachable, remote_icon, scope_label};
use crate::icons;
use crate::window::Window;

/// What the search box says while it is empty, and what a screen reader calls it.
pub(crate) const SEARCH_PLACEHOLDER: &str = "Search by title";
const SEARCH_LABEL: &str = "Search sessions by title";

/// What the new-Session affordance is called.
pub(crate) const NEW_SESSION: &str = "New session";

/// What heads the Outlook group at the end of the selector's menu.
pub(crate) const LOOK_INTO: &str = "Look into";

/// What the Outlook group calls this machine's own Server.
pub(crate) const THIS_MACHINE: &str = "This machine";

/// The badge marking an Unreachable Remote in the "Look into" group.
pub(crate) const UNREACHABLE_BADGE: &str = "unreachable";

/// The dimmed closing line of the "Look into" group.
pub(crate) const PAIR_HINT: &str = "Pair with another machine from shaman in a terminal";

/// What stands between the Remote the Outlook is turned toward and the scope in the selector trigger.
const REMOTE_SEPARATOR: &str = "›";

/// The key of the selector's entry for `scope`.
pub(crate) fn scope_key(scope: &SidebarListingScope) -> String {
    match scope {
        SidebarListingScope::Everywhere => "scope-everywhere".to_owned(),
        SidebarListingScope::AllWorkspaces => "scope-all-workspaces".to_owned(),
        SidebarListingScope::Workspace(workspace) => format!("scope-{}", workspace.id.0),
    }
}

/// The key of the "Look into" entry for `outlook`.
pub(crate) fn outlook_key(outlook: &Outlook) -> String {
    match outlook {
        Outlook::Local => "outlook-local".to_owned(),
        Outlook::Remote(name) => format!("outlook-remote-{name}"),
    }
}

/// What the selector trigger reads: the scope alone on this machine or under Everywhere, and
/// `"<remote> › <scope>"` when turned toward a Remote.
pub(crate) fn trigger_label(window: &Window) -> String {
    let chosen = window.model.sidebar().scope();
    let scope = scope_label(window, chosen);
    if *chosen == SidebarListingScope::Everywhere {
        return scope;
    }
    match window.model.outlook().remote_name() {
        Some(remote) => format!("{remote} {REMOTE_SEPARATOR} {scope}"),
        None => scope,
    }
}

/// Whether `remote` should be marked unreachable in the "Look into" menu: live recovery state when its catalog stream
/// is followed, or the Server's last remembered status otherwise.
fn remote_unreachable_in_menu(window: &Window, remote: &Remote) -> bool {
    let origin = Outlook::Remote(remote.name.clone());
    if is_origin_unreachable(window, &origin) {
        return true;
    }
    !window.model.sidebar().catalog_origins().contains(&origin)
        && remote.status == RemoteStatus::Unavailable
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
        .on_press(Window::new_session)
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

/// The selector: what the Sidebar answers for and which Server the Outlook is turned toward, opening a menu of every
/// scope followed by the "Look into" group.
fn selector(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let c = &kit.c;
    let listed = window.model.sidebar();
    let chosen = listed.scope();
    let outlook = window.model.outlook();
    let glyph = if *chosen != SidebarListingScope::Everywhere
        && let Some(remote) = outlook.remote_name()
    {
        remote_icon(window, remote)
    } else {
        match chosen {
            SidebarListingScope::Workspace(workspace) => workspace
                .icon
                .as_deref()
                .and_then(shaman_icons::glyph)
                .unwrap_or(shaman_icons::FOLDER),
            SidebarListingScope::Everywhere | SidebarListingScope::AllWorkspaces => {
                shaman_icons::FOLDER
            }
        }
    };
    let label = trigger_label(window);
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
    menu = menu.separator().group_label(LOOK_INTO).item(
        MenuItem::new(THIS_MACHINE)
            .key(outlook_key(&Outlook::Local))
            .checked(*outlook == Outlook::Local)
            .on_select(|window: &mut Window| window.turn_outlook(Outlook::Local)),
    );
    for remote in window
        .model
        .remotes()
        .listed()
        .iter()
        .filter(|remote| remote.status != RemoteStatus::Revoked)
    {
        let origin = Outlook::Remote(remote.name.clone());
        let unreachable = remote_unreachable_in_menu(window, remote);
        let incompatible = matches!(remote.status, RemoteStatus::Behind | RemoteStatus::Ahead);
        let icon_color = if unreachable || incompatible {
            c.icon_faint
        } else {
            c.icon_muted
        };
        let mut item = MenuItem::new(remote.name.clone())
            .key(outlook_key(&origin))
            .lead(icons::glyph(
                remote_icon(window, &remote.name),
                13.0,
                icon_color,
            ))
            .checked(*outlook == origin);
        if unreachable {
            item = item
                .badge(UNREACHABLE_BADGE)
                .a11y_label(format!("{}, {UNREACHABLE_BADGE}", remote.name));
        } else if remote.status == RemoteStatus::Behind {
            item = item.badge("behind").disabled(true);
        } else if remote.status == RemoteStatus::Ahead {
            item = item.badge("ahead").disabled(true);
        }
        if !incompatible {
            item = item.on_select(move |window: &mut Window| window.turn_outlook(origin.clone()));
        }
        menu = menu.item(item);
    }
    menu = menu.item(
        MenuItem::new(PAIR_HINT)
            .key("outlook-pair-hint")
            .disabled(true),
    );
    menu.build(kit, layer).w_full()
}
