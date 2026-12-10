//! The settings view's Integrations tab: this machine's GitHub hosts, in the master-detail the Providers tab takes
//! ([`super::split`]). The left pane lists them under their heading, `github.com` first, each with a dot saying how it
//! stands, over a pinned "+ Add GitHub host…"; the right pane is the selected host's ([`detail`]): whether it is on,
//! whom it is signed in as and from where, a re-check, its token, the account `gh` is asked for, its SSH aliases and,
//! for one added by hand, what removes it.
//!
//! What the tab means is the shared model's (`shaman-client-model`'s [`IntegrationsSettings`], the TUI's too), which
//! asks this machine's Server through the runtime and takes what it answers; the window holds only the text of the
//! subview's field and the SSH aliases as they are edited. A subview ([`sheets`]) opens inside the sheet under a
//! `← Integrations / <host> / <subview>` breadcrumb that `Esc` steps back from before it closes the sheet: no dialog
//! stands over another. A Remote's hosts are signed in on the Remote, so none is listed here.
//!
//! Everything a reader does here is an [`IntegrationsAct`], whichever of a key, a press or a later plugin asks it, and
//! goes through [`Window::run_integrations`].

use std::time::Duration;

use rune::{Cursor, El, KeyEvent, LiveRegion, TextEdit, Tx, col, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, Spinner};
use shaman_client_model::integrations::{
    ADD_GITHUB_HOST, Activated, AliasesRefused, ForgeAnswer, HostItem, HostReading, HostStanding,
    IntegrationsEntry, IntegrationsRow, IntegrationsSettings, IntegrationsSheet, TokenFocus,
    ssh_alias,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::settings::SettingGroup;

use super::providers::is_space;
use super::split::{Geometry, SplitKeys, split};
use crate::chords::{ListStep, list_step};
use crate::run::Ask;
use crate::window::Window;

pub(crate) mod detail;
pub(crate) mod sheets;

#[cfg(test)]
mod tests;

/// The height the pinned "+ Add GitHub host…" takes beneath the list.
const LIST_ACTIONS_HEIGHT: f32 = 44.0;

/// Element keys of the tab's list.
pub(crate) const INTEGRATIONS_KEY: &str = "settings-integrations";
pub(crate) const LIST_PANE_KEY: &str = "settings-integrations-list-pane";
pub(crate) const LIST_KEY: &str = "settings-integrations-list";
pub(crate) const LIST_ROWS_KEY: &str = "settings-integrations-rows";
pub(crate) const HEADING_KEY: &str = "settings-integrations-heading";
pub(crate) const READING_KEY: &str = "settings-integrations-reading";
pub(crate) const READ_FAILED_KEY: &str = "settings-integrations-read-failed";
pub(crate) const RETRY_KEY: &str = "settings-integrations-retry";
pub(crate) const ADD_HOST_KEY: &str = "settings-integrations-add-host";

/// Element key of a host's row in the list.
pub(crate) fn row_key(host: &str) -> String {
    format!("settings-integrations-host-{host}")
}

/// Element key of the dot saying how a host stands.
pub(crate) fn dot_key(host: &str) -> String {
    format!("settings-integrations-dot-{host}")
}

/// Element key of the badge on the row of a host turned off.
pub(crate) fn off_key(host: &str) -> String {
    format!("settings-integrations-off-{host}")
}

/// What a reader may do on the Integrations tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum IntegrationsAct {
    /// Selects the host named, whose row was pressed.
    Select(String),
    /// Selects the host named, whose row took the keys.
    Focused(String),
    /// Moves the list's selection, stopping at either end.
    Step(ListStep),
    /// Reads the hosts again, after a read that failed.
    Read,
    /// Turns the selected host on or off, from the list.
    Toggle,
    /// Carries out one of the selected host's items: for its removal, asks, or confirms what was asked.
    Item(HostItem),
    /// Takes back a removal asked and not confirmed, the host's or its token's.
    Keep,
    /// Opens the subview adding a host.
    AddHost,
    /// Does what the open subview is for: checks the token typed, then saves it; adds the host; saves the account or
    /// the aliases.
    Submit,
    /// Asks to remove the saved token, then removes it.
    RemoveToken,
    /// Adds the alias typed to the list being edited.
    AddAlias,
    /// Takes the alias at this place out of the list being edited.
    RemoveAlias(usize),
    /// Steps back from the open subview, dropping what was typed in it.
    Leave,
}

/// What the window holds of the tab beside the shared model's state.
#[derive(Clone, Default)]
pub(crate) struct IntegrationsView {
    /// Whether the model was told the reader is on the tab.
    shown: bool,
    /// The open subview's field as the reader edits it, with its caret: for a token a secure one, which Rune wipes as
    /// it drops. Handed to the model on each edit.
    field: TextEdit,
    /// The SSH aliases being edited.
    aliases: Vec<String>,
    /// Why the alias typed was not added, or none of them saved.
    aliases_refused: Option<String>,
}

impl IntegrationsView {
    /// Forgets what a subview held.
    fn forget_sheet(&mut self) {
        self.field = TextEdit::default();
        self.aliases.clear();
        self.aliases_refused = None;
    }

    /// Stands the tab as already arrived on, for a scene, whose model holds what its Server would have said, with
    /// `token` typed in a token's subview.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose(&mut self, token: &str) {
        self.shown = true;
        self.field = super::providers::manual::secret(token);
    }
}

impl Window {
    /// Whether the Integrations tab is on show.
    fn integrations_shown(&self) -> bool {
        self.settings.is_open() && self.settings.group == SettingGroup::Integrations
    }

    /// Whether one of the tab's subviews is open, in the place of the sheet's category rail.
    pub(super) fn in_integrations_subview(&self) -> bool {
        self.settings.group == SettingGroup::Integrations
            && self.model.integrations().sheet().is_some()
    }

    /// What the model asks of a Forge, for whichever reply the window makes next to carry.
    pub(crate) fn forge_asks(&mut self) -> Vec<Ask> {
        self.model
            .integrations_mut()
            .take_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Forge(ask)))
            .collect()
    }

    /// Tells the model as the reader arrives on the tab, which reads every host afresh, or leaves it by any way, which
    /// drops whatever a subview held; keeps the model's clock while the tab shows, and wakes the window as a countdown
    /// on it next reads differently. True where it did, or where the reader came or went.
    pub(crate) fn poll_integrations(&mut self, tx: &mut Tx) -> bool {
        let shown = self.integrations_shown();
        let now = self.session_clock.now();
        let moved = shown != self.settings.integrations.shown;
        if moved {
            self.settings.integrations.shown = shown;
            self.settings.integrations.forget_sheet();
            let tab = self.model.integrations_mut();
            if shown {
                tab.tick(now);
                tab.arrive();
            } else {
                tab.leave();
            }
            self.reply(Vec::new());
        }
        if !shown {
            return moved;
        }
        let tab = self.model.integrations_mut();
        let counted = tab
            .countdown_changes_at()
            .is_some_and(|changes_at| changes_at.0 <= now.0);
        tab.tick(now);
        if let Some(changes_at) = tab.countdown_changes_at() {
            tx.wake_after(Duration::from_millis(changes_at.0.saturating_sub(now.0)));
        }
        moved || counted
    }

    /// Reads the hosts again where the tab shows: its Server answered afresh, or another Client changed them.
    pub(crate) fn reread_integrations(&mut self) {
        if self.integrations_shown() {
            self.model.integrations_mut().read();
        }
    }

    /// Takes what a Forge ask came to. A subview the answer closed gives the keys back to what opened it, or to the
    /// host it added.
    pub(crate) fn take_forge_answer(&mut self, answer: ForgeAnswer, tx: &mut Tx) {
        let now = self.session_clock.now();
        let tab = self.model.integrations_mut();
        let opened_by = tab.sheet().map(opened_by);
        let selected = tab.selection();
        tab.tick(now);
        tab.take_answer(answer);
        let closed = opened_by.filter(|_| tab.sheet().is_none());
        // The host removed takes what held the keys with it.
        let moved = tab.selection() != selected;
        if closed.is_some() {
            self.settings.integrations.forget_sheet();
        }
        if !self.integrations_shown() {
            return;
        }
        match closed {
            Some(Some(item)) => tx.focus_when_shown(detail::item_key(item), false),
            Some(None) => self.focus_integrations_list(tx),
            None if moved => self.focus_integrations_list(tx),
            None => {}
        }
    }

    /// Steps back a level on the tab: from a removal asked and not confirmed, then from the open subview. Answers
    /// whether there was either.
    pub(super) fn step_back_in_integrations(&mut self, tx: &mut Tx) -> bool {
        if !self.integrations_shown() {
            return false;
        }
        let tab = self.model.integrations();
        let asked = match tab.sheet() {
            Some(IntegrationsSheet::Token(sheet)) => sheet.remove_armed,
            Some(_) => false,
            None => tab
                .selected_host()
                .is_some_and(|host| tab.removal_confirmation(&host.host).is_some()),
        };
        self.run_integrations(
            if asked {
                IntegrationsAct::Keep
            } else {
                IntegrationsAct::Leave
            },
            tx,
        )
    }

    /// Focuses the selected host's row.
    pub(crate) fn focus_integrations_list(&mut self, tx: &mut Tx) {
        let target = match self.model.integrations().selection() {
            IntegrationsRow::Host(host) => row_key(&host),
            IntegrationsRow::AddHost => ADD_HOST_KEY.to_owned(),
        };
        tx.focus_when_shown(target, false);
    }

    /// Opens Settings on this machine's GitHub hosts, as an error's "Open Integrations settings" asks.
    pub(crate) fn open_integrations_settings(&mut self, tx: &mut Tx) {
        if !self.settings.is_open() {
            self.open_settings(tx);
        }
        if self.settings.is_open() {
            self.show_settings_group(SettingGroup::Integrations, false, tx);
        }
    }

    /// Does `act`, answering whether there was anything to do. What it asks of the Server goes out at once. A key held
    /// down does nothing again but walk the hosts, so holding one never confirms what it asked.
    pub(crate) fn run_integrations(&mut self, act: IntegrationsAct, tx: &mut Tx) -> bool {
        let walks = matches!(act, IntegrationsAct::Step(_) | IntegrationsAct::Focused(_));
        if !self.integrations_shown() || (tx.key_repeat() && !walks) {
            return false;
        }
        let now = self.session_clock.now();
        self.model.integrations_mut().tick(now);
        let did = self.do_integrations(act, tx);
        self.reply(Vec::new());
        did
    }

    fn do_integrations(&mut self, act: IntegrationsAct, tx: &mut Tx) -> bool {
        let tab = self.model.integrations_mut();
        match act {
            IntegrationsAct::Select(host) => {
                let key = row_key(&host);
                if !tab.select(IntegrationsRow::Host(host)) {
                    return false;
                }
                tx.focus(key, false);
            }
            IntegrationsAct::Focused(host) => {
                let row = IntegrationsRow::Host(host);
                // The row already chosen keeps what was asked of its host.
                return tab.selection() != row && tab.select(row);
            }
            IntegrationsAct::Step(step) => {
                let hosts = hosts(tab);
                let current = tab.selected_host().map(|host| host.host);
                let at = hosts
                    .iter()
                    .position(|host| Some(&host.host) == current.as_ref())
                    .unwrap_or(0);
                let next = match step {
                    ListStep::Previous => at.saturating_sub(1),
                    ListStep::Next => (at + 1).min(hosts.len() - 1),
                };
                let host = hosts[next].host.clone();
                let key = row_key(&host);
                tab.select(IntegrationsRow::Host(host));
                tx.focus(key.clone(), true);
                tx.scroll_into_view_in(LIST_KEY, key);
            }
            IntegrationsAct::Read => tab.read(),
            IntegrationsAct::Toggle => {
                let Some(host) = tab.selected_host() else {
                    return false;
                };
                tab.toggle_enabled(&host.host);
            }
            IntegrationsAct::Item(item) => return self.do_host_item(item, tx),
            IntegrationsAct::Keep => {
                if tab.disarm() {
                    tx.focus_when_shown(detail::item_key(HostItem::RemoveHost), false);
                } else {
                    tab.focus_token(TokenFocus::Input);
                    tx.focus_when_shown(sheets::REMOVE_TOKEN_KEY, false);
                }
            }
            IntegrationsAct::AddHost => {
                tab.open_add_host();
                self.follow_opened_sheet(tx);
            }
            IntegrationsAct::Submit => self.submit_integrations_sheet(tx),
            IntegrationsAct::RemoveToken => {
                tab.focus_token(TokenFocus::Remove);
                tab.submit();
                if matches!(tab.sheet(), Some(IntegrationsSheet::Token(sheet)) if sheet.remove_armed)
                {
                    tx.focus_when_shown(sheets::REMOVE_TOKEN_CONFIRM_KEY, false);
                }
            }
            IntegrationsAct::AddAlias => {
                self.add_alias();
                tx.focus_when_shown(sheets::FIELD_KEY, false);
            }
            IntegrationsAct::RemoveAlias(index) => {
                let view = &mut self.settings.integrations;
                if index >= view.aliases.len() {
                    return false;
                }
                view.aliases.remove(index);
                view.aliases_refused = None;
                let next = match view.aliases.len() {
                    0 => sheets::FIELD_KEY.to_owned(),
                    left => sheets::remove_alias_key(index.min(left - 1)),
                };
                tx.focus_when_shown(next, false);
            }
            IntegrationsAct::Leave => return self.leave_integrations_sheet(tx),
        }
        true
    }

    /// Carries out `item` of the selected host, following the keys to what it opened or asked.
    fn do_host_item(&mut self, item: HostItem, tx: &mut Tx) -> bool {
        let tab = self.model.integrations_mut();
        if !tab.focus_item(item) {
            return false;
        }
        if let Activated::EditSshAliases(aliases) = tab.activate_item() {
            self.settings.integrations.aliases = aliases;
        }
        let asks = tab
            .selected_host()
            .is_some_and(|host| tab.removal_confirmation(&host.host).is_some());
        if asks {
            tx.focus_when_shown(detail::REMOVAL_CONFIRM_KEY, false);
            tx.scroll_into_view_in(detail::DETAIL_KEY, detail::REMOVAL_KEY);
        }
        self.follow_opened_sheet(tx);
        true
    }

    /// Readies the window's field for the subview just opened, where one was, and hands it the keys.
    fn follow_opened_sheet(&mut self, tx: &mut Tx) {
        let field = match self.model.integrations().sheet() {
            Some(IntegrationsSheet::Token(_)) => super::providers::manual::secret(""),
            Some(IntegrationsSheet::AddHost(_) | IntegrationsSheet::SshAliases(_)) => {
                TextEdit::default()
            }
            Some(IntegrationsSheet::PreferredUser(sheet)) => TextEdit::new(sheet.draft.clone()),
            None => return,
        };
        self.settings.integrations.field = field;
        self.settings.integrations.aliases_refused = None;
        tx.focus_when_shown(sheets::FIELD_KEY, false);
    }

    /// Hands the model the open subview's field as it now reads. An alias is the window's until it is saved.
    fn integrations_field_edited(&mut self) {
        self.settings.integrations.aliases_refused = None;
        self.model
            .integrations_mut()
            .set_draft(&self.settings.integrations.field.text);
    }

    fn submit_integrations_sheet(&mut self, tx: &mut Tx) {
        let tab = self.model.integrations_mut();
        if !matches!(tab.sheet(), Some(IntegrationsSheet::SshAliases(_))) {
            tab.focus_token(TokenFocus::Input);
            tab.submit();
            return;
        }
        // An alias typed and not yet added is one the reader means to save.
        if !self.settings.integrations.field.text.trim().is_empty() && !self.add_alias() {
            tx.focus_when_shown(sheets::FIELD_KEY, false);
            return;
        }
        let saved = self
            .model
            .integrations_mut()
            .save_ssh_aliases(&self.settings.integrations.aliases);
        self.settings.integrations.aliases_refused = match saved {
            // One refused is said beneath the alias at fault.
            Ok(()) | Err(AliasesRefused::Entry(_)) => None,
            Err(AliasesRefused::Unsaved(why)) => Some(why),
        };
    }

    /// Adds the alias typed to those being edited, answering whether it is one; one already there is not added again.
    fn add_alias(&mut self) -> bool {
        let view = &mut self.settings.integrations;
        if view.field.text.trim().is_empty() {
            return false;
        }
        match ssh_alias(&view.field.text) {
            Ok(alias) => {
                if !view.aliases.contains(&alias) {
                    view.aliases.push(alias);
                }
                view.aliases_refused = None;
                crate::pickers::sync_edit(&mut view.field, "");
                true
            }
            Err(why) => {
                view.aliases_refused = Some(why);
                false
            }
        }
    }

    /// Steps back from the open subview, answering whether there was one, and gives the keys back to what opened it.
    fn leave_integrations_sheet(&mut self, tx: &mut Tx) -> bool {
        let tab = self.model.integrations_mut();
        let Some(opened_by) = tab.sheet().map(opened_by) else {
            return false;
        };
        tab.close_sheet();
        self.settings.integrations.forget_sheet();
        tx.focus_when_shown(opened_by.map_or(ADD_HOST_KEY, detail::item_key), false);
        true
    }
}

/// The host's item that opens `sheet`, or none for the one adding a host.
fn opened_by(sheet: &IntegrationsSheet) -> Option<HostItem> {
    match sheet {
        IntegrationsSheet::Token(_) => Some(HostItem::Token),
        IntegrationsSheet::AddHost(_) => None,
        IntegrationsSheet::PreferredUser(_) => Some(HostItem::PreferredUser),
        IntegrationsSheet::SshAliases(_) => Some(HostItem::SshAliases),
    }
}

/// Every host listed, in order.
fn hosts(tab: &IntegrationsSettings) -> Vec<HostReading> {
    tab.entries()
        .into_iter()
        .filter_map(|entry| match entry {
            IntegrationsEntry::Host(host) => Some(*host),
            IntegrationsEntry::Heading(_) | IntegrationsEntry::AddHost => None,
        })
        .collect()
}

/// A handler doing `act`.
fn does(act: IntegrationsAct) -> impl Fn(&mut Window, &mut Tx) + 'static {
    move |window: &mut Window, tx: &mut Tx| {
        window.run_integrations(act.clone(), tx);
    }
}

/// The list's keys: `↑`/`↓` (`⌃P`/`⌃N` on a Mac) move the selection and `Space` turns the selected host on or off.
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.run_integrations(IntegrationsAct::Step(step), tx);
        return true;
    }
    if is_space(ev) {
        window.run_integrations(IntegrationsAct::Toggle, tx);
        return true;
    }
    false
}

/// The tab's body: the master-detail, or the subview opened from it.
pub(crate) fn body(window: &Window, kit: &Kit, geometry: Geometry) -> El {
    let tab = window.model.integrations();
    if let Some(sheet) = tab.sheet() {
        return sheets::body(window, sheet, kit, geometry);
    }
    let mut list = Vec::new();
    if let Some(failure) = tab.read_failure() {
        list.push(read_failed(failure, kit));
    }
    list.push(list_rows(tab, kit));
    if tab.is_reading() {
        list.push(reading(kit));
    }
    let add = row()
        .w_full()
        .h(LIST_ACTIONS_HEIGHT)
        .px(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
        .child(
            Button::new(ADD_GITHUB_HOST)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(does(IntegrationsAct::AddHost))
                .build(kit)
                .key(ADD_HOST_KEY)
                .w_full(),
        );
    split(
        SplitKeys {
            frame: INTEGRATIONS_KEY,
            list_pane: LIST_PANE_KEY,
            list: LIST_KEY,
            detail: detail::DETAIL_KEY,
        },
        geometry,
        list,
        (add, LIST_ACTIONS_HEIGHT),
        detail::view(window, kit),
        kit,
    )
}

/// What stands beneath `github.com` while the hosts are first read.
fn reading(kit: &Kit) -> El {
    row()
        .key(READING_KEY)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .child(Spinner::new().size(12.0).color(kit.c.text_muted).build(kit))
        .child(
            text("Reading GitHub hosts…")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

/// Why the hosts could not be read, with what reads them again, over those last read.
fn read_failed(failure: String, kit: &Kit) -> El {
    col()
        .w_full()
        .px(16.0)
        .pt(10.0)
        .gap(8.0)
        .child(
            text(failure)
                .key(READ_FAILED_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(kit.c.danger.fg)
                .wrap(),
        )
        .child(
            Button::new("Try again")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(does(IntegrationsAct::Read))
                .build(kit)
                .key(RETRY_KEY),
        )
}

/// The hosts under their heading. What adds one is pinned beneath the list instead.
fn list_rows(tab: &IntegrationsSettings, kit: &Kit) -> El {
    let selection = tab.selection();
    let entries = tab.entries();
    let total = entries
        .iter()
        .filter(|entry| matches!(entry, IntegrationsEntry::Host(_)))
        .count();
    let mut rows = col()
        .key(LIST_ROWS_KEY)
        .role("listbox")
        .label(SettingGroup::Integrations.label())
        .focus_group()
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(2.0)
        .on_key(list_key);
    let mut position = 0;
    for entry in entries {
        match entry {
            IntegrationsEntry::Heading(heading) => {
                rows = rows.child(
                    text(heading)
                        .key(HEADING_KEY)
                        .role("heading")
                        .level(3)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_faint)
                        .px(8.0)
                        .py(3.0),
                );
            }
            IntegrationsEntry::Host(host) => {
                position += 1;
                let selected = selection == IntegrationsRow::Host(host.host.clone());
                rows = rows.child(host_row(&host, selected, (position, total), kit));
            }
            IntegrationsEntry::AddHost => {}
        }
    }
    rows
}

/// One host's row: its name, "Off" where it is turned off, and the dot saying how it stands.
fn host_row(
    host: &HostReading,
    selected: bool,
    (position, total): (usize, usize),
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut trailing = row().gap(6.0).center_y();
    if host.standing == HostStanding::Off {
        trailing = trailing.child(
            Badge::new(HostStanding::Off.label())
                .variant(BadgeVariant::Subtle)
                .build(kit)
                .key(off_key(&host.host)),
        );
    }
    trailing = trailing.child(
        detail::standing_dot(host.standing, 6.0, kit)
            .key(dot_key(&host.host))
            .a11y_hidden(),
    );
    let focused = host.host.clone();
    let item = row()
        .key(row_key(&host.host))
        .role("option")
        .label(host.host.clone())
        .description(host.standing.label())
        .position_in_set(position, total)
        .focusable(true)
        .focus_selected(selected)
        .w_full()
        .h(32.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .cursor(Cursor::Pointer)
        .on_focus_change(move |window: &mut Window, has_focus: bool, tx: &mut Tx| {
            if has_focus {
                window.run_integrations(IntegrationsAct::Focused(focused.clone()), tx);
            }
        })
        .on_press(does(IntegrationsAct::Select(host.host.clone())))
        .child(
            text(host.host.clone())
                .font(if selected {
                    kit.ty.ui_medium
                } else {
                    kit.ty.ui
                })
                .color(if host.enabled {
                    c.text_base
                } else {
                    c.text_muted
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(trailing);
    if selected {
        item.fill(c.layer_03)
    } else {
        kit.interactive(item)
    }
}
