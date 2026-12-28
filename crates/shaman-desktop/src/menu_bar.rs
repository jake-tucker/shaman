//! The macOS application menu bar, generated from the shared catalog's listed commands (spec E11, ADR-0084).
//!
//! Top-level menus appear in the Mac order: **Shaman**, **Edit**, **View**, **Session**, **Workspace**, **Agent**,
//! **Window** — with no File and no Help menu. **Edit** and **Window** are Rune's own standard menus, and **Hide** and
//! **Quit** in the Shaman menu are Rune's own too, so they stay live even while something stands over the window.
//!
//! Each listed command sits in the menu its group names, in the palette's order, under the title the model says holds
//! right now (never a check mark), with `"…"` appended where the command opens a picker, dialog, or settings view.
//! Every app item is marked `keys_first` so a key the window's own hooks want (such as `⌘O` omitting a Question in a
//! Questionnaire) is taken there first. Every app item dims while anything stands over the window (whole-window state,
//! modal overlay, or open menu), and by `ClientModel::command_availability` otherwise.
//!
//! Delivery goes through [`crate::os::MenuBar`], with a recording stand-in for headless tests on all three platforms.
//! Menus are declared on macOS alone (`Platform::Mac`, and `AppHandle::set_menu` / `App::standard_menus` are compiled
//! only under `#[cfg(target_os = "macos")]`).

use std::sync::LazyLock;

use rune::{KeyPlatform, Shortcut};
#[cfg(any(target_os = "macos", test))]
use rune::{MenuItem, Tx};
use shaman_client_model::chord::{self, Chord, Key, Modifiers};
use shaman_client_model::commands::{CommandGroup, SemanticCommandId, listed_commands};
use shaman_protocol::ClientKind;

use crate::platform::Platform;
use crate::window::Window;

#[cfg(test)]
mod tests;

/// The catalog groups in the order macOS places the app's custom menus: the app menu (**Shaman**), then the named
/// top-level menus between Rune's standard **Edit** and **Window** menus (**View**, **Session**, **Workspace**,
/// **Agent**).
const MENU_GROUPS: [CommandGroup; 5] = [
    CommandGroup::App,
    CommandGroup::View,
    CommandGroup::Session,
    CommandGroup::Workspace,
    CommandGroup::Agent,
];

/// Where an entry sits in the macOS menu bar.
#[cfg_attr(
    not(any(target_os = "macos", test)),
    allow(
        dead_code,
        reason = "only macOS sends items to Rune and tests inspect them on every platform"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuLocation {
    /// The app menu (**Shaman**), inserted after About and above Rune's own Services, Hide, and Quit.
    App,
    /// A named top-level menu (**View**, **Session**, **Workspace**, **Agent**).
    Named(&'static str),
}

/// One entry in the menu bar list sent to Rune (or recorded by the test stand-in).
#[cfg_attr(
    not(any(target_os = "macos", test)),
    allow(
        dead_code,
        reason = "only macOS sends items to Rune and tests inspect them on every platform"
    )
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuEntry {
    /// A separator line in `MenuLocation`.
    Separator(MenuLocation),
    /// An actionable command item.
    Item(MenuItemSpec),
}

/// One command item in the macOS menu bar.
#[cfg_attr(
    not(any(target_os = "macos", test)),
    allow(
        dead_code,
        reason = "only macOS sends items to Rune and tests inspect them on every platform"
    )
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuItemSpec {
    pub(crate) id: SemanticCommandId,
    pub(crate) location: MenuLocation,
    pub(crate) title: String,
    /// The macOS key equivalent declared by the shared catalog, where the command has one.
    pub(crate) key_equivalent: Option<Shortcut>,
    /// Whether the window's own key hooks see the key equivalent before the menu item runs (`MenuItem::keys_first`).
    /// Always `true` for every item of the app's.
    pub(crate) keys_first: bool,
    /// Whether the item can act right now (`false` while anything stands over the window, or when
    /// `ClientModel::command_availability` refuses it).
    pub(crate) enabled: bool,
    /// Whether the item carries a check mark. Always `false`: toggle commands change title instead.
    pub(crate) checked: bool,
}

fn location_for(group: CommandGroup) -> MenuLocation {
    match group {
        CommandGroup::App => MenuLocation::App,
        CommandGroup::View => MenuLocation::Named("View"),
        CommandGroup::Session => MenuLocation::Named("Session"),
        CommandGroup::Workspace => MenuLocation::Named("Workspace"),
        CommandGroup::Agent => MenuLocation::Named("Agent"),
    }
}

/// Converts a catalog [`Chord`] resolved for macOS into Rune's [`Shortcut`] for native menu key equivalents.
pub(crate) fn mac_shortcut(chord: Chord) -> Shortcut {
    let mut parts = Vec::new();
    if chord.modifiers.contains(Modifiers::CONTROL) {
        parts.push("ctrl");
    }
    if chord.modifiers.contains(Modifiers::ALT) {
        parts.push("alt");
    }
    if chord.modifiers.contains(Modifiers::SHIFT) {
        parts.push("shift");
    }
    if chord.modifiers.contains(Modifiers::COMMAND) || chord.modifiers.contains(Modifiers::PRIMARY)
    {
        parts.push("cmd");
    }
    let owned_key;
    let key_name = match chord.key {
        Key::Char('-') => "minus",
        Key::Char('=') => "equal",
        Key::Char(',') => "comma",
        Key::Char('.') => "period",
        Key::Char('/') => "slash",
        Key::Char(';') => "semicolon",
        Key::Char('\'') => "quote",
        Key::Char('[') => "bracketleft",
        Key::Char(']') => "bracketright",
        Key::Char('\\') => "backslash",
        Key::Char('`') => "backquote",
        Key::Char(' ') => "space",
        Key::Char(ch) => {
            owned_key = ch.to_ascii_lowercase().to_string();
            owned_key.as_str()
        }
        Key::Enter => "enter",
        Key::Esc => "escape",
        Key::Tab => "tab",
        Key::Backspace => "backspace",
        Key::Delete => "delete",
        Key::Up => "up",
        Key::Down => "down",
        Key::Left => "left",
        Key::Right => "right",
        Key::Home => "home",
        Key::End => "end",
        Key::PageUp => "pageup",
        Key::PageDown => "pagedown",
        Key::F(n) => {
            owned_key = format!("f{n}");
            owned_key.as_str()
        }
    };
    parts.push(key_name);
    let spec = parts.join("+");
    Shortcut::parse_on(&spec, KeyPlatform::Mac).unwrap_or_else(|error| {
        panic!("catalog macOS chord {chord:?} ({spec:?}) is not a valid Rune Shortcut: {error}")
    })
}

/// One entry as the catalog alone decides it, before the window says how it reads and whether it can act.
enum Slot {
    Separator(MenuLocation),
    Item {
        id: SemanticCommandId,
        location: MenuLocation,
        opens_picker: bool,
        key_equivalent: Option<Shortcut>,
    },
}

/// The menu bar's entries as the catalog decides them, worked out once: [`sync`] asks for them in every frame.
fn slots() -> &'static [Slot] {
    static SLOTS: LazyLock<Vec<Slot>> = LazyLock::new(|| {
        let mut slots = Vec::new();
        for group in MENU_GROUPS {
            let location = location_for(group);
            let commands = listed_commands().filter(|command| {
                command.group() == Some(group)
                    && command.offered_to_on(ClientKind::Desktop, chord::Platform::MacOs)
                    // "Quit Shaman" is Rune's own built-in Quit item in the Shaman menu, not a second one.
                    && command.id != SemanticCommandId::ApplicationExit
            });
            for command in commands {
                if group == CommandGroup::App
                    && (command.id == SemanticCommandId::SettingsOpen
                        || command.id == SemanticCommandId::RemoteRetry)
                {
                    // Rune inserts app-menu items immediately after About and before its own separator above
                    // Services / Hide / Quit, so frame Settings… in its own section above Retry remote and Restart
                    // server.
                    slots.push(Slot::Separator(MenuLocation::App));
                }
                slots.push(Slot::Item {
                    id: command.id,
                    location,
                    opens_picker: command.listed.is_some_and(|listed| listed.opens_picker),
                    key_equivalent: command
                        .window
                        .and_then(|window_chord| window_chord.on(chord::Platform::MacOs))
                        .map(mac_shortcut),
                });
            }
        }
        slots
    });
    &SLOTS
}

/// Builds the full list of app menu bar entries for `window`'s current state.
pub(crate) fn build(window: &Window) -> Vec<MenuEntry> {
    let covered = window.window_covered();
    let ctx = window.availability_context();
    let panes = window.pane_visibility();
    slots()
        .iter()
        .map(|slot| match slot {
            Slot::Separator(location) => MenuEntry::Separator(*location),
            Slot::Item {
                id,
                location,
                opens_picker,
                key_equivalent,
            } => {
                let base_title = window.model.command_title(*id, ClientKind::Desktop, panes);
                let title = if *opens_picker {
                    format!("{base_title}…")
                } else {
                    base_title.to_owned()
                };
                MenuEntry::Item(MenuItemSpec {
                    id: *id,
                    location: *location,
                    title,
                    key_equivalent: key_equivalent.clone(),
                    keys_first: true,
                    enabled: !covered
                        && window.model.command_availability(*id, &ctx).is_available(),
                    checked: false,
                })
            }
        })
        .collect()
}

/// Recomputes the desired macOS menu bar for `window` and sends it through `window.services.menu_bar` whenever any
/// entry's title, enabled state, or structure changed. Does nothing on Windows and Linux.
pub(crate) fn sync(window: &mut Window) {
    if window.platform != Platform::Mac {
        return;
    }
    let desired = build(window);
    if window.menu_bar.as_deref() == Some(desired.as_slice()) {
        return;
    }
    if window.services.menu_bar.set(&desired) {
        window.menu_bar = Some(desired);
    }
}

/// Translates `entries` into Rune's [`MenuItem`]s for `AppHandle::set_menu`.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn to_rune_items(entries: &[MenuEntry]) -> Vec<MenuItem<Window>> {
    entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Separator(MenuLocation::App) => MenuItem::separator(),
            MenuEntry::Separator(MenuLocation::Named(name)) => MenuItem::separator().menu(*name),
            MenuEntry::Item(spec) => {
                let id = spec.id;
                let mut item = MenuItem::with_action(
                    spec.title.clone(),
                    move |window: &mut Window, tx: &mut Tx| {
                        window.run_menu_command(id, tx);
                    },
                )
                .id(id.as_str())
                .enabled(spec.enabled)
                .checked(spec.checked);
                if spec.keys_first {
                    item = item.keys_first();
                }
                if let MenuLocation::Named(name) = spec.location {
                    item = item.menu(name);
                }
                if let Some(shortcut) = &spec.key_equivalent {
                    item = item.key_equivalent(shortcut.clone());
                }
                item
            }
        })
        .collect()
}

#[cfg(any(target_os = "macos", test))]
impl Window {
    /// Carries out `id` when chosen from the macOS menu bar, ignoring stale clicks if something now stands over the
    /// window.
    pub(crate) fn run_menu_command(&mut self, id: SemanticCommandId, tx: &mut Tx) {
        if self.window_covered() {
            return;
        }
        let _ = self.run_command(id, tx);
    }
}
