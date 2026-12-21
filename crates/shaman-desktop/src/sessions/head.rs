//! The Sidebar's head: the search box by Title, and under it the selector naming what the Sidebar answers for —
//! Everywhere, all workspaces, or one Workspace — and turning the Outlook ("Look into" this machine and every paired
//! Remote), with the new-Session affordance beside it.

use rune::{El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::{IconButton, IconButtonVariant, Kit, Menu, MenuItem, TextInput};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::keys::KeySurface;
use shaman_client_model::sidebar::SidebarListingScope;
use shaman_protocol::{Outlook, Remote, RemoteStatus};

use super::{SidebarItem, is_origin_unreachable, remote_icon, scope_label};
use crate::chords::{command_label, list_step, tooltip_with_chord};
use crate::composer::bare;
use crate::icons;
use crate::window::Window;

#[derive(Clone, Debug)]
pub(crate) struct LookIntoReturn {
    surface: KeySurface,
    peeked: bool,
}

impl Window {
    pub(crate) fn look_into(&mut self, tx: &mut Tx) {
        let peeked = !self.panes.sidebar.is_open() && !self.panes.sidebar.is_peeking();
        self.sidebar.look_into.get_or_insert(LookIntoReturn {
            surface: self.model.key_surface(),
            peeked,
        });
        if peeked {
            self.panes.sidebar.peek();
        }
        self.sidebar.choosing_scope = true;
        tx.focus_when_shown(outlook_key(self.model.outlook()), true);
    }

    pub(crate) fn leave_look_into(&mut self) -> Option<KeySurface> {
        self.sidebar.choosing_scope = false;
        let previous = self.sidebar.look_into.take()?;
        if previous.peeked {
            self.panes.sidebar.end_peek();
        }
        Some(previous.surface)
    }

    fn dismiss_look_into(&mut self, tx: &mut Tx) {
        if let Some(surface) = self.leave_look_into() {
            self.restore_focus_to(surface, tx);
        }
    }

    fn choose_machine(&mut self, outlook: Outlook, tx: &mut Tx) {
        if self.model.outlook() == &outlook {
            self.dismiss_look_into(tx);
        } else {
            self.turn_outlook(outlook);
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

/// What heads the Outlook group at the end of the selector's menu.
pub(crate) const LOOK_INTO: &str = "Look into";

/// What the Outlook group calls this machine's own Server.
pub(crate) const THIS_MACHINE: &str = "This machine";

/// The badge marking an Unreachable Remote in the "Look into" group.
pub(crate) const UNREACHABLE_BADGE: &str = "unreachable";

/// The dimmed closing line of the "Look into" group.
pub(crate) const PAIR_HINT: &str = "Pair with a machine…";

/// Element key of the Windows-only WSL item in the "Look into" group.
pub(crate) const OUTLOOK_WSL_KEY: &str = "outlook-wsl";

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

/// Whether `remote` should be marked unreachable in the "Look into" menu: the Server's remembered `Unavailable` status,
/// plus live recovery state while its catalog stream is followed.
fn remote_unreachable_in_menu(window: &Window, remote: &Remote) -> bool {
    let origin = Outlook::Remote(remote.name.clone());
    if window.catalog_origins().contains(&origin) {
        is_origin_unreachable(window, &origin) || remote.status == RemoteStatus::Unavailable
    } else {
        remote.status == RemoteStatus::Unavailable
    }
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
    let mut new = IconButton::new(&rune_kit::glyphs::PLUS)
        .variant(IconButtonVariant::GhostMuted)
        .label(NEW_SESSION)
        .disabled(!window.model.access_on(window.model.outlook()).operates())
        .on_press(|window: &mut Window, tx: &mut Tx| {
            window.new_session();
            window.focus_main_foot(tx);
        })
        .build(kit)
        .key("new-session")
        .preserve_focus_on_press(true);
    let not_allowed = window
        .model
        .access_on(window.model.outlook())
        .why_not_operated();
    if let Some(why) = not_allowed {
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
        .focusable(true)
        .press_on_return()
        .expanded(window.sidebar.choosing_scope)
        .on_press(|window: &mut Window, tx: &mut Tx| {
            if window.sidebar.choosing_scope {
                window.dismiss_look_into(tx);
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
        .on_close_tx(Window::dismiss_look_into);
    for scope in listed.scopes() {
        let is_chosen = scope == *chosen;
        let label = scope_label(window, &scope);
        let key = scope_key(&scope);
        menu = menu.item(
            MenuItem::new(label)
                .key(key)
                .checked(is_chosen)
                .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.dismiss_look_into(tx);
                    window.choose_scope(scope.clone());
                }),
        );
    }
    menu = menu.separator().group_label(LOOK_INTO).item(
        MenuItem::new(THIS_MACHINE)
            .key(outlook_key(&Outlook::Local))
            .checked(*outlook == Outlook::Local)
            .on_select_tx(|window: &mut Window, tx: &mut Tx| {
                window.choose_machine(Outlook::Local, tx)
            }),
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
        let looks_into = origin.clone();
        let icon_color = if unreachable {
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
            .checked(*outlook == origin)
            .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                window.choose_machine(origin.clone(), tx)
            });
        // What it lets this side do stands beneath its name whether it answers or not; one too old to say says nothing.
        let summary = window.model.access_on(&looks_into).summary();
        if let Some(summary) = &summary {
            item = item.description(summary.clone());
        }
        if unreachable {
            item = item.badge(UNREACHABLE_BADGE);
        }
        if unreachable || summary.is_some() {
            let spoken = std::iter::once(remote.name.clone())
                .chain(unreachable.then(|| UNREACHABLE_BADGE.to_owned()))
                .chain(summary);
            item = item.a11y_label(spoken.collect::<Vec<_>>().join(", "));
        }
        menu = menu.item(item);
    }
    for machine in window.model.machines() {
        let Some(offer) = machine.held_offer() else {
            continue;
        };
        let id = offer.id;
        let label = format!("Review offer from {}", machine.label());
        menu = menu.item(
            MenuItem::new(label.clone())
                .key(format!("outlook-offer-{id}"))
                .a11y_label(label)
                .on_select_tx(move |w: &mut Window, tx: &mut Tx| {
                    w.manage_from_sidebar(tx);
                    w.offer_action(id, SemanticCommandId::ConnectAcceptOffer, tx);
                }),
        );
    }
    menu = menu.item(
        MenuItem::new("Manage remote access…")
            .key("outlook-manage")
            .on_select_tx(Window::manage_from_sidebar),
    );
    if window.platform == crate::platform::Platform::Windows {
        let wsl_label = window.model.wsl().entry_label();
        menu = menu.item(MenuItem::new(wsl_label).key(OUTLOOK_WSL_KEY).on_select_tx(
            |window: &mut Window, tx: &mut Tx| {
                let _ = window.run_command(SemanticCommandId::WslOpen, tx);
            },
        ));
    }
    menu = menu.item(
        MenuItem::new(PAIR_HINT)
            .key("outlook-pair-hint")
            .on_select_tx(|window: &mut Window, tx: &mut Tx| {
                window.leave_look_into();
                window.run_command(SemanticCommandId::PairOpen, tx);
            }),
    );
    menu.build(kit, layer).w_full()
}
