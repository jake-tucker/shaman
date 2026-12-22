//! The Sidebar's head: the search box by Title, and under it the selector naming what the Sidebar answers for — all
//! workspaces, one machine, or one Workspace — with the new-Session affordance beside it. `/connect` opens the same
//! menu on the machines to begin on instead, which moves the Landing.

use rune::{El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::{IconButton, IconButtonVariant, Kit, Menu, MenuItem, TextInput};
use shaman_client_model::client::CommandAvailability;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::keys::KeySurface;
use shaman_client_model::listing::ListingScope;
use shaman_client_model::remotes::machine_label;
use shaman_protocol::{Origin, RemoteStatus};

use super::{SidebarItem, is_origin_unreachable, remote_icon, scope_label};
use crate::chords::{command_label, list_step, tooltip_with_chord};
use crate::composer::bare;
use crate::icons;
use crate::window::Window;

#[derive(Clone, Debug)]
pub(crate) struct MachineChoiceReturn {
    surface: KeySurface,
    peeked: bool,
}

impl Window {
    pub(crate) fn choose_where_to_begin(&mut self, tx: &mut Tx) {
        let peeked = !self.panes.sidebar.is_open() && !self.panes.sidebar.is_peeking();
        self.sidebar
            .machine_choice
            .get_or_insert(MachineChoiceReturn {
                surface: self.model.key_surface(),
                peeked,
            });
        if peeked {
            self.panes.sidebar.peek();
        }
        self.sidebar.choosing_scope = true;
        tx.focus_when_shown(machine_key(self.model.landing_origin()), true);
    }

    pub(crate) fn leave_machine_choice(&mut self) -> Option<KeySurface> {
        self.sidebar.choosing_scope = false;
        let previous = self.sidebar.machine_choice.take()?;
        if previous.peeked {
            self.panes.sidebar.end_peek();
        }
        Some(previous.surface)
    }

    fn dismiss_machine_choice(&mut self, tx: &mut Tx) {
        if let Some(surface) = self.leave_machine_choice() {
            self.restore_focus_to(surface, tx);
        }
    }

    fn choose_machine(&mut self, origin: Origin, tx: &mut Tx) {
        if self.model.landing_origin() == &origin && self.model.open().route().is_none() {
            self.dismiss_machine_choice(tx);
        } else {
            self.move_landing(origin);
        }
    }
}

/// How many readable rows `PageUp` / `PageDown` steps in the Sidebar's list.
const SIDEBAR_PAGE_STEP: isize = 10;

/// What the search box says while it is empty, and what a screen reader calls it.
pub(crate) const SEARCH_PLACEHOLDER: &str = "Search by title";
const SEARCH_LABEL: &str = "Search sessions by title";

/// What the new-Session affordance is called.
pub(crate) const NEW_SESSION: &str = "New session";

/// What heads the machines `/connect` offers to begin on.
pub(crate) const BEGIN_ON: &str = "Begin on";

/// The badge marking an Unreachable Remote in the selector's menu.
pub(crate) const UNREACHABLE_BADGE: &str = "unreachable";

/// The pairing action at the end of the selector's menu.
pub(crate) const PAIR_HINT: &str = "Pair with a machine…";

/// Element key of the Windows-only WSL item in the selector's menu.
pub(crate) const MACHINE_WSL_KEY: &str = "machine-wsl";

/// The key of the selector's entry for `scope`.
pub(crate) fn scope_key(scope: &ListingScope) -> String {
    match scope {
        ListingScope::AllWorkspaces => "scope-all-workspaces".to_owned(),
        ListingScope::Origin(Origin::Local) => "scope-this-machine".to_owned(),
        ListingScope::Origin(Origin::Remote(name)) => format!("scope-remote-{name}"),
        ListingScope::Workspace {
            origin: Origin::Local,
            workspace,
        } => format!("scope-{}", workspace.id.0),
        ListingScope::Workspace {
            origin: Origin::Remote(name),
            workspace,
        } => format!("scope-on-{name}-{}", workspace.id.0),
    }
}

/// The key of the "Begin on" entry for `origin`.
pub(crate) fn machine_key(origin: &Origin) -> String {
    match origin {
        Origin::Local => "machine-local".to_owned(),
        Origin::Remote(name) => format!("machine-remote-{name}"),
    }
}

/// Whether the Remote `origin` should be marked unreachable in the selector's menu, as its own Server last said or its
/// catalog stream says since.
fn remote_unreachable_in_menu(window: &Window, origin: &Origin) -> bool {
    let unavailable = origin
        .remote_name()
        .and_then(|name| window.model.remotes().named(name))
        .is_some_and(|remote| remote.status == RemoteStatus::Unavailable);
    unavailable || is_origin_unreachable(window, origin)
}

/// The menu item standing for the machine `origin`: a Remote by its Icon, with what it lets this side do and whether it
/// is out of reach.
pub(crate) fn machine_item(window: &Window, origin: &Origin, kit: &Kit) -> MenuItem {
    let label = machine_label(origin).to_owned();
    let item = MenuItem::new(label.clone());
    let Some(remote) = origin.remote_name() else {
        return item;
    };
    let c = &kit.c;
    let unreachable = remote_unreachable_in_menu(window, origin);
    let icon_color = if unreachable {
        c.icon_faint
    } else {
        c.icon_muted
    };
    let mut item = item.lead(icons::glyph(remote_icon(window, remote), 13.0, icon_color));
    // What it lets this side do stands beneath its name whether it answers or not; one too old to say says nothing.
    let summary = window.model.access_on(origin).summary();
    if let Some(summary) = &summary {
        item = item.description(summary.clone());
    }
    if unreachable {
        item = item.badge(UNREACHABLE_BADGE);
    }
    if unreachable || summary.is_some() {
        let spoken = std::iter::once(label)
            .chain(unreachable.then(|| UNREACHABLE_BADGE.to_owned()))
            .chain(summary);
        item = item.a11y_label(spoken.collect::<Vec<_>>().join(", "));
    }
    item
}

/// The head: the search box, then the selector and the affordance beside it.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let active_row = (window.model.key_surface() == KeySurface::Sidebar)
        .then(|| window.focused_sidebar_item().map(|item| item.key()))
        .flatten();
    let search = TextInput::new(&window.sidebar.search)
        .label(SEARCH_LABEL)
        .placeholder(SEARCH_PLACEHOLDER)
        .width(None)
        .leading_icon(kit.glyph.search)
        .active_descendant(active_row)
        .on_edit(|window: &mut Window| &mut window.sidebar.search)
        .on_change(|window: &mut Window, _| window.seed_sidebar_highlight())
        .on_key(sidebar_search_key)
        .build(kit)
        .key("sidebar-search");
    let availability = window.model.command_availability(
        SemanticCommandId::SessionNew,
        &window.availability_context(),
    );
    let mut new = IconButton::new(&rune_kit::glyphs::PLUS)
        .variant(IconButtonVariant::GhostMuted)
        .label(NEW_SESSION)
        .disabled(!availability.is_available())
        .on_press(|window: &mut Window, tx: &mut Tx| {
            window.new_session();
            window.focus_main_foot(tx);
        })
        .build(kit)
        .key("new-session")
        .preserve_focus_on_press(true);
    if let CommandAvailability::Unavailable(why) = availability {
        new = new.help(why);
    } else if let Some(chord) = command_label(window.platform, SemanticCommandId::SessionNew) {
        new = new
            .help(tooltip_with_chord(NEW_SESSION, &chord))
            .shortcut_hint(chord);
    } else {
        new = new.help(NEW_SESSION);
    }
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

/// Keys while the Sidebar's search box holds focus: list keys (`↑`/`↓`, plus `⌃N`/`⌃P` on a Mac alone) move the
/// highlighted row, `PageUp`/`PageDown` page, `Return` opens the highlighted row and returns the keys to the
/// composer, and `⌘D` / `Ctrl+D` asks to delete the highlighted row. `Menu` and `Shift+F10` are left to Rune, which
/// opens the active descendant row's context menu.
fn sidebar_search_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.model.key_surface() != KeySurface::Sidebar {
        return false;
    }
    if crate::chords::matches(
        window.platform,
        ev,
        shaman_client_model::chord::Chord::primary('d'),
    ) {
        if !tx.key_repeat() {
            let _ = window.delete_highlighted_sidebar_row();
        }
        return true;
    }
    if let Some(step) = list_step(window.platform, ev) {
        window.step_sidebar_highlight(step.delta(), tx);
        return true;
    }
    if bare(ev.mods) {
        match ev.key {
            Key::Left | Key::Right
                if window.focused_sidebar_item() == Some(SidebarItem::Heading) =>
            {
                if window.sidebar.shelf.expanded() != (ev.key == Key::Right) {
                    window.toggle_settled(tx);
                }
                return true;
            }
            Key::PageUp => {
                window.step_sidebar_highlight(-SIDEBAR_PAGE_STEP, tx);
                return true;
            }
            Key::PageDown => {
                window.step_sidebar_highlight(SIDEBAR_PAGE_STEP, tx);
                return true;
            }
            Key::Enter => {
                return window.activate_sidebar_item(tx);
            }
            _ => {}
        }
    }
    false
}

/// The selector: what the Sidebar answers for, opening a menu of every scope, or, where `/connect` opened it, of the
/// machines to begin on.
fn selector(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let c = &kit.c;
    let listed = window.model.sidebar();
    let chosen = listed.scope();
    let glyph = match chosen {
        ListingScope::Workspace { workspace, .. } => workspace
            .icon
            .as_deref()
            .and_then(shaman_icons::glyph)
            .unwrap_or(shaman_icons::FOLDER),
        ListingScope::Origin(Origin::Remote(remote)) => remote_icon(window, remote),
        ListingScope::Origin(Origin::Local) | ListingScope::AllWorkspaces => shaman_icons::FOLDER,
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
        .focusable(true)
        .press_on_return()
        .expanded(window.sidebar.choosing_scope)
        .on_press(|window: &mut Window, tx: &mut Tx| {
            if window.sidebar.choosing_scope {
                window.dismiss_machine_choice(tx);
            } else {
                window.sidebar.choosing_scope = true;
            }
        });
    let mut menu = Menu::new("scope-menu")
        .label("Sidebar scope")
        .trigger(trigger)
        .open(window.sidebar.choosing_scope)
        .min_width(220.0)
        // The menu dismissed, by Escape or a press outside it; the window's own close is nothing of this.
        .on_close_tx(Window::dismiss_machine_choice);
    if window.sidebar.machine_choice.is_some() {
        let landing_origin = window.model.landing_origin();
        let remotes = window
            .model
            .remotes()
            .listed()
            .iter()
            .filter(|remote| remote.status != RemoteStatus::Revoked)
            .map(|remote| Origin::Remote(remote.name.clone()));
        menu = menu.group_label(BEGIN_ON);
        for origin in std::iter::once(Origin::Local).chain(remotes) {
            menu = menu.item(
                machine_item(window, &origin, kit)
                    .key(machine_key(&origin))
                    .checked(*landing_origin == origin)
                    .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                        window.choose_machine(origin.clone(), tx)
                    }),
            );
        }
    } else {
        for scope in listed.scopes() {
            let item = match &scope {
                ListingScope::Origin(origin) => machine_item(window, origin, kit),
                ListingScope::AllWorkspaces | ListingScope::Workspace { .. } => {
                    MenuItem::new(scope_label(window, &scope))
                }
            };
            menu = menu.item(
                item.key(scope_key(&scope))
                    .checked(scope == *chosen)
                    .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                        window.dismiss_machine_choice(tx);
                        window.choose_scope(scope.clone());
                    }),
            );
        }
    }
    menu = menu.separator();
    for machine in window.model.machines() {
        let Some(offer) = machine.held_offer() else {
            continue;
        };
        let id = offer.id;
        let label = format!("Review offer from {}", machine.label());
        menu = menu.item(
            MenuItem::new(label.clone())
                .key(format!("machine-offer-{id}"))
                .a11y_label(label)
                .on_select_tx(move |w: &mut Window, tx: &mut Tx| {
                    w.manage_from_sidebar(tx);
                    w.offer_action(id, SemanticCommandId::ConnectAcceptOffer, tx);
                }),
        );
    }
    menu = menu.item(
        MenuItem::new("Manage remote access…")
            .key("machine-manage")
            .on_select_tx(Window::manage_from_sidebar),
    );
    if window.platform == crate::platform::Platform::Windows {
        let wsl_label = window.model.wsl().entry_label();
        menu = menu.item(MenuItem::new(wsl_label).key(MACHINE_WSL_KEY).on_select_tx(
            |window: &mut Window, tx: &mut Tx| {
                let _ = window.run_command(SemanticCommandId::WslOpen, tx);
            },
        ));
    }
    menu = menu.item(
        MenuItem::new(PAIR_HINT)
            .key("machine-pair-hint")
            .on_select_tx(|window: &mut Window, tx: &mut Tx| {
                window.run_command(SemanticCommandId::PairOpen, tx);
            }),
    );
    menu.build(kit, layer).w_full()
}
