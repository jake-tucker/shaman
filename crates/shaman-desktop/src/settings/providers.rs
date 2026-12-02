//! The settings view's Providers tab (spec #919, Slice G): every Provider this machine's Server hosts, Native and ACP,
//! in a two-column master-detail inside the `900×640 pt` sheet.
//!
//! The left pane lists them as `shaman-client-model`'s [`provider_management`] groups them, **Configured providers**
//! over **Detected on this machine**, each row its Provider's glyph, name, badge and an Availability dot, with the
//! actions that add a Provider pinned beneath. The right pane is the selected Provider's: where it runs from and what
//! it overrides, its Enablement, an update the ACP Registry offers and the note a change left Working Sessions,
//! its Availability in plain words with "Re-check", how it is launched (its `env` by key names alone: the values stay
//! with the form editing a definition by hand), its Approval Posture as each choice's plain words beside its Config
//! Document spelling, every other Setting configuring it (Codex's "Reasoning summary"), and what removes it.
//!
//! What the tab reads it reads from the Server's loopback `GET /v1/providers` through the window's own requests
//! ([`crate::run::own`]): on showing, and again whenever the Server pushes its Settings or its Model Catalog, so two
//! windows stay in step. A Setting it changes goes through the same administration call every Setting does, shown at
//! once and sprung back with the settings view's own failure words where the Server refuses it.
//!
//! The ACP Registry browser and the form defining an ACP Provider by hand open inside the sheet as a
//! [`ProvidersSubview`], under a `← Providers` breadcrumb that `Esc` steps back from before it closes the sheet; what
//! each draws is [`subview_body`]'s.

use std::collections::HashMap;

use rune::{
    Cursor, El, Key as RuneKey, KeyEvent, LiveRegion, ScrollSpec, TextStyle, Tx, col, el, icon,
    row, text,
};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, Spinner, Switch};
use shaman_client_model::provider_management::{
    self, AvailabilityTone, ProviderGroup, ProvidersListed,
};
use shaman_protocol::{
    AcpPermissions, ProviderId, ProviderInventory, ProviderInventoryEntry, ProviderKind,
    ProviderSource,
    settings::{AcpProviderSetting, SettingDescriptor, SettingValues, provider_settings},
};

use super::{SAVE_FAILED_MESSAGE, choice_words};
use crate::chords::{ListStep, list_step};
use crate::composer::bare;
use crate::icons;
use crate::run::Ask;
use crate::run::own::{OwnAnswer, OwnRequest, ProviderFailure, ProvidersAnswer, ProvidersRequest};
use crate::window::Window;

pub(crate) mod removal;

#[cfg(test)]
mod tests;

/// The sheet's size on the Providers tab, in points, capped by the window less its margins.
pub(crate) const SHEET_WIDTH: f32 = 900.0;
pub(crate) const SHEET_HEIGHT: f32 = 640.0;

/// Sheet width below which the list stacks over the detail and each Approval Posture choice takes two lines.
pub(crate) const TWO_COLUMN_FLOOR: f32 = 640.0;

/// The list pane's width beside the detail.
pub(crate) const LIST_PANE_WIDTH: f32 = 276.0;

/// The sheet's header and footer heights, fixed so the body between them has a height of its own to bound its
/// scroll viewports by.
pub(crate) const HEADER_HEIGHT: f32 = 52.0;
pub(crate) const FOOTER_HEIGHT: f32 = 48.0;

/// The height the pinned add actions take beneath the list: one above the other beside the detail, side by side
/// where the list stacks over it.
const LIST_ACTIONS_HEIGHT: f32 = 80.0;
const STACKED_LIST_ACTIONS_HEIGHT: f32 = 44.0;

/// The list's height where it stacks over the detail.
const STACKED_LIST_HEIGHT: f32 = 200.0;

/// The pinned actions adding a Provider, which open their own subview.
pub(crate) const BROWSE_REGISTRY: &str = "Browse ACP registry…";
pub(crate) const ADD_MANUAL: &str = "Add manual ACP provider…";

/// The footer's actions.
pub(crate) const CHECK_FOR_UPDATES: &str = "Check for updates";
pub(crate) const CHECKING_FOR_UPDATES: &str = "Checking for updates…";
pub(crate) const RECHECK_AVAILABILITY: &str = "Re-check availability";
pub(crate) const RECHECKING_AVAILABILITY: &str = "Checking availability…";

/// Element keys of the Providers tab.
pub(crate) const PROVIDERS_KEY: &str = "settings-providers";
pub(crate) const LIST_PANE_KEY: &str = "settings-providers-list-pane";
pub(crate) const LIST_KEY: &str = "settings-providers-list";
pub(crate) const LIST_ROWS_KEY: &str = "settings-providers-rows";
pub(crate) const LIST_STATUS_KEY: &str = "settings-providers-status";
pub(crate) const LIST_RETRY_KEY: &str = "settings-providers-retry";
pub(crate) const BROWSE_KEY: &str = "settings-providers-browse";
pub(crate) const ADD_MANUAL_KEY: &str = "settings-providers-add-manual";
pub(crate) const DETAIL_KEY: &str = "settings-provider-detail";
pub(crate) const TITLE_KEY: &str = "settings-provider-title";
pub(crate) const SOURCE_KEY: &str = "settings-provider-source";
pub(crate) const SHADOWED_KEY: &str = "settings-provider-shadowed";
pub(crate) const ENABLE_KEY: &str = "settings-provider-enable";
pub(crate) const UPDATE_KEY: &str = "settings-provider-update";
pub(crate) const UPDATE_BUTTON_KEY: &str = "settings-provider-update-button";
pub(crate) const NOTICE_KEY: &str = "settings-provider-notice";
pub(crate) const AVAILABILITY_KEY: &str = "settings-provider-availability";
pub(crate) const RECHECK_KEY: &str = "settings-provider-recheck";
pub(crate) const DETECTED_KEY: &str = "settings-provider-detected";
pub(crate) const LAUNCH_KEY: &str = "settings-provider-launch";
pub(crate) const INSTALL_KEY: &str = "settings-provider-install";
pub(crate) const POSTURE_KEY: &str = "settings-provider-posture";
pub(crate) const EDIT_KEY: &str = "settings-provider-edit";
pub(crate) const REMOVE_KEY: &str = "settings-provider-remove";
pub(crate) const ERROR_KEY: &str = "settings-provider-error";
pub(crate) const FOOT_NOTE_KEY: &str = "settings-foot-note";
pub(crate) const CHECK_UPDATES_KEY: &str = "settings-check-updates";
pub(crate) const RECHECK_ALL_KEY: &str = "settings-recheck";
pub(crate) const SUBVIEW_KEY: &str = "settings-providers-subview";

/// Element key of a group's heading in the list.
pub(crate) fn group_key(group: ProviderGroup) -> &'static str {
    match group {
        ProviderGroup::Configured => "settings-providers-group-configured",
        ProviderGroup::Detected => "settings-providers-group-detected",
    }
}

/// Element key of a Provider's row in the list.
pub(crate) fn row_key(provider: &ProviderId) -> String {
    format!("settings-provider-row-{provider}")
}

/// Element key of a Provider row's badge.
pub(crate) fn badge_key(provider: &ProviderId) -> String {
    format!("settings-provider-badge-{provider}")
}

/// Element key of a Provider row's Availability dot.
pub(crate) fn dot_key(provider: &ProviderId) -> String {
    format!("settings-provider-dot-{provider}")
}

/// Element key of one Approval Posture choice: `setting` names the Setting the choices are of.
pub(crate) fn posture_choice_key(setting: &str, choice_index: usize) -> String {
    format!("settings-provider-posture-{setting}-{choice_index}")
}

/// Element key of a Provider Setting's "Reset".
pub(crate) fn setting_reset_key(setting: &str) -> String {
    format!("settings-provider-reset-{setting}")
}

/// Element key of a Provider Setting's spelling beside one choice.
pub(crate) fn posture_spelling_key(setting: &str, choice_index: usize) -> String {
    format!("settings-provider-spelling-{setting}-{choice_index}")
}

/// What the Providers tab shows beneath its header: the master-detail, or a surface opened from it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ProvidersSubview {
    #[default]
    Detail,
    /// The ACP Registry browser.
    Registry,
    /// The form defining an ACP Provider by hand: a new one, or the one named.
    ManualForm { editing: Option<ProviderId> },
}

impl ProvidersSubview {
    /// The subview's name in its breadcrumb.
    fn title(&self) -> &'static str {
        match self {
            Self::Detail => "Providers",
            Self::Registry => "ACP registry",
            Self::ManualForm { editing: None } => "Add manual ACP provider",
            Self::ManualForm { editing: Some(_) } => "Edit manual ACP provider",
        }
    }
}

/// A Provider Setting change awaiting the Server's answer, shown in the meantime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingChange {
    Enabled(bool),
    Permissions(AcpPermissions),
}

/// The removal confirmation while open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemovalDialog {
    pub(crate) provider: ProviderId,
    pub(crate) name: String,
    pub(crate) removal: provider_management::Removal,
    /// The request in flight, while one is.
    pub(crate) removing: Option<u64>,
    /// What the Server refused it with, shown inside the dialog.
    pub(crate) failure: Option<ProviderFailure>,
}

/// What the window holds of the Providers tab.
#[derive(Clone, Debug)]
pub(crate) struct ProvidersView {
    inventory: Option<ProviderInventory>,
    /// The read in flight, while one is.
    reading: Option<u64>,
    read_failure: Option<String>,
    selected: Option<ProviderId>,
    pub(crate) subview: ProvidersSubview,
    checking_updates: Option<u64>,
    rechecking: Option<u64>,
    /// Why the footer's last check failed.
    foot_failure: Option<String>,
    updating: Option<(u64, ProviderId)>,
    /// A note left on one Provider by the last change made to it: what draining it left, or why it failed.
    notice: Option<(ProviderId, String)>,
    pub(crate) removal: Option<RemovalDialog>,
    /// Setting changes in flight, by the Setting request each awaits, and the Provider whose last one failed.
    pending: HashMap<ProviderId, (u64, PendingChange)>,
    failed: Option<ProviderId>,
    next_request_id: u64,
}

impl Default for ProvidersView {
    fn default() -> Self {
        Self {
            inventory: None,
            reading: None,
            read_failure: None,
            selected: None,
            subview: ProvidersSubview::Detail,
            checking_updates: None,
            rechecking: None,
            foot_failure: None,
            updating: None,
            notice: None,
            removal: None,
            pending: HashMap::new(),
            failed: None,
            next_request_id: 1,
        }
    }
}

impl ProvidersView {
    fn take_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        id
    }

    /// The Provider the detail shows: the one chosen, else the first listed.
    pub(crate) fn selected_entry(&self) -> Option<&ProviderInventoryEntry> {
        let inventory = self.inventory.as_ref()?;
        let listed = provider_management::listed(inventory);
        self.selected
            .as_ref()
            .and_then(|selected| listed.in_order().find(|entry| entry.id == *selected))
            .or_else(|| listed.in_order().next())
    }

    /// Forgets what is in flight and open, as the sheet shuts or its Server is attached again; the inventory last
    /// read stays to show while the next read runs.
    pub(crate) fn clear_transient(&mut self) {
        self.reading = None;
        self.checking_updates = None;
        self.rechecking = None;
        self.updating = None;
        self.foot_failure = None;
        self.notice = None;
        self.removal = None;
        self.pending.clear();
        self.failed = None;
        self.subview = ProvidersSubview::Detail;
    }

    /// Takes `inventory` as read, keeping the Provider chosen where it is still listed.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose(&mut self, inventory: ProviderInventory, selected: Option<&str>) {
        self.inventory = Some(inventory);
        self.selected = selected.map(ProviderId::new);
    }

    /// Notes `note` on `provider`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_notice(&mut self, provider: &str, note: &str) {
        self.notice = Some((ProviderId::new(provider), note.to_owned()));
    }

    /// Settles the Setting change `request_id` was, where it was one of this tab's, keeping the Provider's error
    /// where `failed`. Answers whether it was.
    pub(crate) fn settle_setting(&mut self, request_id: u64, failed: bool) -> bool {
        let Some(provider) = self
            .pending
            .iter()
            .find_map(|(provider, (id, _))| (*id == request_id).then(|| provider.clone()))
        else {
            return false;
        };
        self.pending.remove(&provider);
        if failed {
            self.failed = Some(provider);
        } else if self.failed.as_ref() == Some(&provider) {
            self.failed = None;
        }
        true
    }

    /// Whether `entry` is on as shown now: a change in flight, else the Settings, else the inventory.
    fn shown_enabled(&self, entry: &ProviderInventoryEntry, window: &Window) -> bool {
        match self.pending.get(&entry.id) {
            Some((_, PendingChange::Enabled(on))) => *on,
            _ => provider_management::enabled_in(entry, window.model.settings()),
        }
    }

    /// An ACP Provider's Approval Posture as shown now.
    fn shown_permissions(&self, provider: &ProviderId, window: &Window) -> AcpPermissions {
        match self.pending.get(provider) {
            Some((_, PendingChange::Permissions(permissions))) => *permissions,
            _ => window.model.settings().acp_permissions(provider),
        }
    }
}

impl Window {
    /// Asks for the Providers afresh unless a read is in flight.
    pub(crate) fn read_providers(&mut self) {
        if self.settings.providers.reading.is_some() {
            return;
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.reading = Some(request_id);
        self.reply(vec![providers_ask(ProvidersRequest::Read { request_id })]);
    }

    /// Whether the Providers tab is on show, so what the Server pushes about its Providers is read again.
    pub(crate) fn providers_shown(&self) -> bool {
        self.settings.is_open() && self.settings.tab == super::SettingsTab::Providers
    }

    /// The asks owed after the Server pushed its Settings or its Model Catalog: the Providers read again, where they
    /// are on show.
    pub(crate) fn providers_follow_push(&mut self) -> Vec<Ask> {
        if !self.providers_shown() || self.settings.providers.reading.is_some() {
            return Vec::new();
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.reading = Some(request_id);
        vec![providers_ask(ProvidersRequest::Read { request_id })]
    }

    /// Takes the answer to one of the window's own requests.
    pub(crate) fn take_own(&mut self, tx: &mut Tx, answer: OwnAnswer) -> Vec<Ask> {
        let OwnAnswer::Providers(answer) = answer;
        let view = &mut self.settings.providers;
        let mut read_again = false;
        match answer {
            ProvidersAnswer::Read { request_id, result } => {
                if view.reading != Some(request_id) {
                    return Vec::new();
                }
                view.reading = None;
                match result {
                    Ok(inventory) => {
                        view.inventory = Some(inventory);
                        view.read_failure = None;
                    }
                    Err(failure) => view.read_failure = Some(failure.message),
                }
            }
            ProvidersAnswer::UpdatesChecked { request_id, result } => {
                if view.checking_updates != Some(request_id) {
                    return Vec::new();
                }
                view.checking_updates = None;
                view.foot_failure = result
                    .err()
                    .map(|failure| format!("Couldn't check for updates. {}", failure.message));
                read_again = true;
            }
            ProvidersAnswer::AvailabilityRechecked { request_id, result } => {
                if view.rechecking != Some(request_id) {
                    return Vec::new();
                }
                view.rechecking = None;
                view.foot_failure = result
                    .err()
                    .map(|failure| format!("Couldn't check availability. {}", failure.message));
                read_again = true;
            }
            ProvidersAnswer::Updated {
                request_id,
                provider,
                result,
            } => {
                if view.updating.as_ref().map(|(id, _)| *id) != Some(request_id) {
                    return Vec::new();
                }
                view.updating = None;
                let note = match result {
                    Ok(update) => {
                        let updated = format!("Updated to v{}.", update.install.version);
                        Some(
                            match provider_management::draining_note(update.draining_sessions) {
                                Some(draining) => format!("{updated} {draining}"),
                                None => updated,
                            },
                        )
                    }
                    Err(failure) => Some(format!("Couldn't update. {}", failure.message)),
                };
                if let Some(note) = note {
                    tx.announce(note.clone(), LiveRegion::Polite);
                    view.notice = Some((provider, note));
                }
                read_again = true;
            }
            ProvidersAnswer::Removed {
                request_id,
                provider,
                result,
            } => {
                let Some(dialog) = view
                    .removal
                    .as_mut()
                    .filter(|dialog| dialog.removing == Some(request_id))
                else {
                    return Vec::new();
                };
                dialog.removing = None;
                match result {
                    Ok(()) => {
                        view.removal = None;
                        if view.selected.as_ref() == Some(&provider) {
                            view.selected = None;
                        }
                        read_again = true;
                        self.focus_providers_list(tx);
                    }
                    Err(failure) => {
                        tx.announce(failure.message.clone(), LiveRegion::Assertive);
                        dialog.failure = Some(failure);
                    }
                }
            }
        }
        if read_again && self.settings.providers.reading.is_none() {
            let request_id = self.settings.providers.take_request_id();
            self.settings.providers.reading = Some(request_id);
            return vec![providers_ask(ProvidersRequest::Read { request_id })];
        }
        Vec::new()
    }

    /// Focuses the list's selected row, or the list itself where it has none yet.
    pub(crate) fn focus_providers_list(&mut self, tx: &mut Tx) {
        let target = self
            .settings
            .providers
            .selected_entry()
            .map(|entry| row_key(&entry.id))
            .unwrap_or_else(|| LIST_KEY.to_owned());
        tx.focus_when_shown(target, false);
    }

    /// Chooses `provider` for the detail.
    fn select_provider(&mut self, provider: ProviderId, tx: &mut Tx, show_ring: bool) {
        let key = row_key(&provider);
        self.settings.providers.selected = Some(provider);
        tx.focus(key.clone(), show_ring);
        tx.scroll_into_view_in(LIST_KEY, key);
    }

    /// Steps the list's selection by `step`, stopping at either end.
    fn step_provider(&mut self, step: ListStep, tx: &mut Tx) {
        let Some(inventory) = self.settings.providers.inventory.as_ref() else {
            return;
        };
        let ids = provider_management::listed(inventory)
            .in_order()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let current = self
            .settings
            .providers
            .selected_entry()
            .and_then(|entry| ids.iter().position(|id| *id == entry.id))
            .unwrap_or(0);
        let next = match step {
            ListStep::Previous => current.saturating_sub(1),
            ListStep::Next => (current + 1).min(ids.len() - 1),
        };
        self.select_provider(ids[next].clone(), tx, true);
    }

    /// Turns `provider` on or off.
    pub(crate) fn set_provider_enabled(&mut self, provider: &ProviderId, on: bool) {
        let Some(entry) = self
            .settings
            .providers
            .inventory
            .as_ref()
            .and_then(|inventory| inventory.entry(provider))
        else {
            return;
        };
        let Some(mutation) = provider_management::enablement_change(entry, on) else {
            return;
        };
        let request_id = self.settings.take_request_id();
        let view = &mut self.settings.providers;
        view.pending
            .insert(provider.clone(), (request_id, PendingChange::Enabled(on)));
        view.failed = None;
        self.reply(vec![Ask::Runtime(
            shaman_client_runtime::RuntimeRequest::MutateSetting {
                request_id,
                mutation: Box::new(mutation),
            },
        )]);
    }

    /// Turns the selected Provider on where it is off, and off where it is on.
    fn toggle_selected_provider(&mut self) {
        let Some((provider, on)) = self.settings.providers.selected_entry().map(|entry| {
            (
                entry.id.clone(),
                self.settings.providers.shown_enabled(entry, self),
            )
        }) else {
            return;
        };
        self.set_provider_enabled(&provider, !on);
    }

    /// Pins an ACP Provider's Approval Posture to `permissions`, or takes the pin out where `permissions` is none.
    fn set_acp_permissions(&mut self, provider: &ProviderId, permissions: Option<AcpPermissions>) {
        let shown = self.settings.providers.shown_permissions(provider, self);
        if Some(shown) == permissions {
            return;
        }
        let mutation = match permissions {
            Some(permissions) => provider_management::acp_permissions_change(provider, permissions),
            None => provider_management::acp_permissions_reset(provider),
        };
        let request_id = self.settings.take_request_id();
        self.settings.providers.pending.insert(
            provider.clone(),
            (
                request_id,
                PendingChange::Permissions(permissions.unwrap_or_default()),
            ),
        );
        self.settings.providers.failed = None;
        self.reply(vec![Ask::Runtime(
            shaman_client_runtime::RuntimeRequest::MutateSetting {
                request_id,
                mutation: Box::new(mutation),
            },
        )]);
    }

    /// Asks the Server to look at what the ACP Registry offers now, which the Providers are then read against.
    pub(crate) fn check_provider_updates(&mut self) {
        if self.settings.providers.checking_updates.is_some() {
            return;
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.checking_updates = Some(request_id);
        self.settings.providers.foot_failure = None;
        self.reply(vec![providers_ask(ProvidersRequest::CheckForUpdates {
            request_id,
        })]);
    }

    /// Asks the Server to look at every Provider's Availability again.
    pub(crate) fn recheck_provider_availability(&mut self) {
        if self.settings.providers.rechecking.is_some() {
            return;
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.rechecking = Some(request_id);
        self.settings.providers.foot_failure = None;
        self.reply(vec![providers_ask(ProvidersRequest::RecheckAvailability {
            request_id,
        })]);
    }

    /// Updates `provider` to what the ACP Registry offers now.
    fn update_provider(&mut self, provider: ProviderId) {
        if self.settings.providers.updating.is_some() {
            return;
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.updating = Some((request_id, provider.clone()));
        self.settings.providers.notice = None;
        self.reply(vec![providers_ask(ProvidersRequest::Update {
            request_id,
            provider,
        })]);
    }

    /// Opens `subview` inside the sheet.
    pub(crate) fn open_providers_subview(&mut self, subview: ProvidersSubview, tx: &mut Tx) {
        self.settings.providers.subview = subview;
        tx.focus_when_shown(super::SETTINGS_BACK_KEY, false);
    }

    /// Steps back from a subview to the Providers, answering whether there was one to step back from.
    pub(crate) fn leave_providers_subview(&mut self, tx: &mut Tx) -> bool {
        if self.settings.providers.subview == ProvidersSubview::Detail {
            return false;
        }
        self.settings.providers.subview = ProvidersSubview::Detail;
        self.focus_providers_list(tx);
        true
    }
}

fn providers_ask(request: ProvidersRequest) -> Ask {
    Ask::Own(OwnRequest::Providers(request))
}

/// The list's keys: `↑`/`↓` (`⌃P`/`⌃N` on a Mac) move the selection and `Space` turns the selected Provider on or off.
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.step_provider(step, tx);
        return true;
    }
    if !bare(ev.mods) {
        return false;
    }
    match &ev.key {
        RuneKey::Text(text) if text == " " => {
            if !tx.key_repeat() {
                window.toggle_selected_provider();
            }
            true
        }
        _ => false,
    }
}

/// The sizes the Providers tab is laid out at.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Geometry {
    /// The height between the header and the footer.
    pub(crate) body_height: f32,
    /// Whether the list stacks over the detail.
    pub(crate) narrow: bool,
}

/// The Providers tab's body: the master-detail, or the subview opened from it.
pub(crate) fn body(window: &Window, kit: &Kit, geometry: Geometry) -> El {
    let view = &window.settings.providers;
    if view.subview != ProvidersSubview::Detail {
        return subview_body(window, kit, geometry);
    }
    let c = &kit.c;
    let listed = view
        .inventory
        .as_ref()
        .map(provider_management::listed)
        .unwrap_or_default();
    let list_height = if geometry.narrow {
        STACKED_LIST_HEIGHT.min(geometry.body_height * 0.45)
    } else {
        geometry.body_height
    };
    let actions_height = if geometry.narrow {
        STACKED_LIST_ACTIONS_HEIGHT
    } else {
        LIST_ACTIONS_HEIGHT
    };
    let detail_height = if geometry.narrow {
        (geometry.body_height - list_height).max(0.0)
    } else {
        geometry.body_height
    };

    let mut list_pane = col()
        .key(LIST_PANE_KEY)
        .fill(c.layer_01)
        .min_w(0.0)
        .h(list_height)
        .child(
            col()
                .key(LIST_KEY)
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                // A grown viewport's own bound: a `max_h` alone collapses it to 0 pt in Rune.
                .h((list_height - actions_height).max(0.0))
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list_rows(window, &listed, kit)),
        )
        .child(list_actions(kit, geometry.narrow, actions_height));
    list_pane = if geometry.narrow {
        list_pane
            .w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
    } else {
        list_pane
            .w(LIST_PANE_WIDTH)
            .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
    };

    let detail = col()
        .key(DETAIL_KEY)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h(detail_height)
        .fill(c.bg_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(detail_content(window, kit, geometry.narrow));

    let frame = if geometry.narrow {
        col().w_full()
    } else {
        row().w_full()
    };
    frame
        .key(PROVIDERS_KEY)
        .h(geometry.body_height)
        .min_h(0.0)
        .child(list_pane)
        .child(detail)
}

/// The list's rows under their group headings, or what stands in for them before the Providers are read.
fn list_rows(window: &Window, listed: &ProvidersListed<'_>, kit: &Kit) -> El {
    let c = &kit.c;
    let view = &window.settings.providers;
    let mut rows = col()
        .key(LIST_ROWS_KEY)
        .role("listbox")
        .label("Providers")
        .focus_group()
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(2.0)
        .on_key(list_key);
    if view.inventory.is_none() {
        let status = match &view.read_failure {
            Some(failure) => col()
                .key(LIST_STATUS_KEY)
                .w_full()
                .px(8.0)
                .py(8.0)
                .gap(8.0)
                .child(
                    text(format!("Couldn't read providers. {failure}"))
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                )
                .child(
                    Button::new("Try again")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(Window::read_providers)
                        .build(kit)
                        .key(LIST_RETRY_KEY),
                ),
            None => row()
                .key(LIST_STATUS_KEY)
                .px(8.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .child(Spinner::new().size(12.0).color(c.text_muted).build(kit))
                .child(
                    text("Reading providers…")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        };
        return rows.child(status);
    }
    let selected = view.selected_entry().map(|entry| entry.id.clone());
    let total = listed.configured.len() + listed.detected.len();
    let mut position = 0;
    for (group, entries) in [
        (ProviderGroup::Configured, &listed.configured),
        (ProviderGroup::Detected, &listed.detected),
    ] {
        if entries.is_empty() {
            continue;
        }
        rows = rows.child(
            text(group.heading())
                .key(group_key(group))
                .role("heading")
                .level(3)
                .font(kit.ty.small_medium)
                .color(c.text_faint)
                .px(8.0)
                .pt(if group == ProviderGroup::Configured {
                    3.0
                } else {
                    12.0
                })
                .pb(3.0),
        );
        for entry in entries.iter() {
            position += 1;
            rows = rows.child(list_row(
                window,
                entry,
                selected.as_ref() == Some(&entry.id),
                (position, total),
                kit,
            ));
        }
    }
    rows
}

/// One Provider's row: its glyph, name, badge and Availability dot.
fn list_row(
    window: &Window,
    entry: &ProviderInventoryEntry,
    selected: bool,
    (position, total): (usize, usize),
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let view = &window.settings.providers;
    let enabled = view.shown_enabled(entry, window);
    let availability = shown_availability(window, entry, enabled);
    let dot_colour = dot_colour(availability.tone, kit);
    let badge = provider_management::list_badge(entry, enabled);
    let mut trailing = row().gap(6.0).center_y();
    if let Some(badge) = badge {
        let variant = match badge {
            provider_management::ListBadge::Update => BadgeVariant::Accent,
            provider_management::ListBadge::Off | provider_management::ListBadge::Manual => {
                BadgeVariant::Subtle
            }
        };
        trailing = trailing.child(
            Badge::new(badge.label())
                .variant(variant)
                .build(kit)
                .key(badge_key(&entry.id)),
        );
    }
    trailing = trailing.child(
        el().key(dot_key(&entry.id))
            .size(6.0, 6.0)
            .radius(3.0)
            .fill(dot_colour),
    );
    let glyph = glyph_of(entry);
    let id = entry.id.clone();
    let mut description = availability.headline.clone();
    if let Some(badge) = badge {
        description = format!("{}, {description}", badge.label());
    }
    let item = row()
        .key(row_key(&entry.id))
        .role("option")
        .label(entry.display_name.clone())
        .description(description)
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
        .on_focus_change({
            let id = id.clone();
            move |window: &mut Window, focused: bool, _| {
                if focused {
                    window.settings.providers.selected = Some(id.clone());
                }
            }
        })
        .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
            window.select_provider(id.clone(), tx, false);
        })
        .child(icons::glyph(
            glyph,
            13.0,
            if enabled { c.icon_base } else { c.icon_faint },
        ))
        .child(
            text(entry.display_name.clone())
                .font(if selected {
                    kit.ty.ui_medium
                } else {
                    kit.ty.ui
                })
                .color(if enabled { c.text_base } else { c.text_muted })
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

/// The actions pinned beneath the list.
fn list_actions(kit: &Kit, narrow: bool, height: f32) -> El {
    let frame = if narrow {
        row().equal_columns(2).center_y()
    } else {
        col().justify_center()
    };
    frame
        .w_full()
        .h(height)
        .px(8.0)
        .py(8.0)
        .gap(4.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
        .child(
            Button::new(BROWSE_REGISTRY)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press_tx(|window: &mut Window, tx: &mut Tx| {
                    window.open_providers_subview(ProvidersSubview::Registry, tx);
                })
                .build(kit)
                .key(BROWSE_KEY)
                .grid_cell(0)
                .w_full(),
        )
        .child(
            Button::new(ADD_MANUAL)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press_tx(|window: &mut Window, tx: &mut Tx| {
                    window
                        .open_providers_subview(ProvidersSubview::ManualForm { editing: None }, tx);
                })
                .build(kit)
                .key(ADD_MANUAL_KEY)
                .grid_cell(1)
                .w_full(),
        )
}

/// The glyph a Provider is drawn with: its own, or the ACP Provider glyph.
fn glyph_of(entry: &ProviderInventoryEntry) -> char {
    shaman_icons::provider_glyph_for(&entry.id, Some(entry.kind))
        .unwrap_or(shaman_icons::ACP_PROVIDER)
}

/// How a Provider's Availability reads as shown now: off where it is off, being checked while every Provider is.
fn shown_availability(
    window: &Window,
    entry: &ProviderInventoryEntry,
    enabled: bool,
) -> provider_management::AvailabilityWords {
    if !enabled {
        return provider_management::availability_words(
            &shaman_protocol::ProviderCatalogStatus::Disabled,
        );
    }
    if window.settings.providers.rechecking.is_some() {
        return provider_management::availability_words(
            &shaman_protocol::ProviderCatalogStatus::Refreshing,
        );
    }
    provider_management::availability_words(&entry.availability)
}

fn dot_colour(tone: AvailabilityTone, kit: &Kit) -> rune::Color {
    let c = &kit.c;
    match tone {
        AvailabilityTone::Ready => c.success.icon,
        AvailabilityTone::Warning | AvailabilityTone::Checking => c.warning.icon,
        AvailabilityTone::Unavailable | AvailabilityTone::Failed => c.danger.icon,
        AvailabilityTone::Off => c.icon_faint,
    }
}

/// The selected Provider's detail.
fn detail_content(window: &Window, kit: &Kit, narrow: bool) -> El {
    let c = &kit.c;
    let view = &window.settings.providers;
    let Some(entry) = view.selected_entry() else {
        return col().w_full().py(40.0).center().child(
            text(if view.inventory.is_some() {
                "No providers"
            } else {
                "Reading providers…"
            })
            .font(kit.ty.ui)
            .color(c.text_muted),
        );
    };
    let enabled = view.shown_enabled(entry, window);
    let mut content = col()
        .w_full()
        .px(20.0)
        .py(16.0)
        .gap(14.0)
        .min_w(0.0)
        .child(identity(entry, enabled, kit));
    if view.failed.as_ref() == Some(&entry.id) {
        content = content.child(
            text(SAVE_FAILED_MESSAGE)
                .key(ERROR_KEY)
                .font(kit.ty.small)
                .color(c.danger.fg)
                .wrap(),
        );
    }
    if let Some(shadowed) = shadowed_callout(entry, kit) {
        content = content.child(shadowed);
    }
    if let Some(update) = update_callout(window, entry, kit) {
        content = content.child(update);
    }
    if let Some((provider, note)) = &view.notice
        && *provider == entry.id
    {
        content = content.child(
            callout(kit, CalloutTone::Info).key(NOTICE_KEY).child(
                text(note.clone())
                    .font(kit.ty.small)
                    .color(c.info.fg)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
        );
    }
    content = content.child(availability_card(window, entry, enabled, kit));
    if provider_management::group_of(entry) == ProviderGroup::Detected {
        content = content.child(
            callout(kit, CalloutTone::Neutral).key(DETECTED_KEY).child(
                text("Found on this machine. Shaman leaves it alone until you turn it on.")
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
        );
    }
    if let Some(launch) = launch_summary(entry, kit) {
        content = content.child(launch);
    }
    if let Some(install) = install_summary(entry, kit) {
        content = content.child(install);
    }
    content = content.child(posture_section(window, entry, narrow, kit));
    for descriptor in other_settings(entry) {
        content = content.child(segmented_setting(window, descriptor, kit));
    }
    if let Some(actions) = lifecycle_actions(entry, kit) {
        content = content.child(actions);
    }
    content
}

/// The Provider's glyph, name, ID and source, beside its Enablement.
fn identity(entry: &ProviderInventoryEntry, enabled: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut source = row().gap(6.0).center_y().child(
        Badge::new(provider_management::source_words(entry))
            .variant(BadgeVariant::Neutral)
            .build(kit)
            .key(SOURCE_KEY),
    );
    if entry
        .registry
        .as_ref()
        .is_some_and(|install| install.checksum_verified == Some(false))
    {
        source = source.child(
            Badge::new("Unverified checksum")
                .variant(BadgeVariant::Subtle)
                .build(kit),
        );
    }
    let id = entry.id.clone();
    let switch = Switch::new(enabled)
        .label(format!("Turn on {}", entry.display_name))
        .hide_label()
        .on_toggle(move |window: &mut Window| {
            let Some(on) = window
                .settings
                .providers
                .inventory
                .as_ref()
                .and_then(|inventory| inventory.entry(&id))
                .map(|entry| window.settings.providers.shown_enabled(entry, window))
            else {
                return;
            };
            window.set_provider_enabled(&id, !on);
        })
        .build(kit)
        .key(ENABLE_KEY);
    row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .min_w(0.0)
                        .child(icons::glyph(glyph_of(entry), 16.0, c.icon_base))
                        .child(
                            text(entry.display_name.clone())
                                .key(TITLE_KEY)
                                .role("heading")
                                .level(3)
                                .font(kit.ty.body_medium)
                                .color(c.text_base)
                                .truncate()
                                .min_w(0.0),
                        )
                        .child(
                            text(entry.id.to_string())
                                .font(kit.ty.mono)
                                .color(c.text_faint)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(source),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    text(if enabled { "On" } else { "Off" })
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .child(switch),
        )
}

#[derive(Clone, Copy)]
enum CalloutTone {
    Neutral,
    Info,
}

/// A box a note stands in.
fn callout(kit: &Kit, tone: CalloutTone) -> El {
    let c = &kit.c;
    let (fill, border) = match tone {
        CalloutTone::Neutral => (c.layer_02, c.border_base),
        CalloutTone::Info => (c.info.bg, c.info.border),
    };
    row()
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(10.0)
        .center_y()
        .radius(kit.radius.md)
        .fill(fill)
        .border(1.0, border)
}

/// What the Provider's source overrides, and what runs once it is removed.
fn shadowed_callout(entry: &ProviderInventoryEntry, kit: &Kit) -> Option<El> {
    let lines = provider_management::shadowed_words(entry);
    if lines.is_empty() {
        return None;
    }
    let c = &kit.c;
    let mut words = col().grow(1.0).min_w(0.0).gap(2.0);
    for line in &lines {
        words = words.child(
            text(format!("{line}."))
                .font(kit.ty.small_medium)
                .color(c.text_base)
                .wrap(),
        );
    }
    if let Some(reverts_to) =
        provider_management::removal(entry).and_then(|removal| removal.reverts_to)
    {
        words = words.child(
            text(format!(
                "Removing this definition runs it from {reverts_to} again."
            ))
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap(),
        );
    }
    Some(
        callout(kit, CalloutTone::Neutral)
            .key(SHADOWED_KEY)
            .child(words),
    )
}

/// The update the ACP Registry offers, with what updates to it.
fn update_callout(window: &Window, entry: &ProviderInventoryEntry, kit: &Kit) -> Option<El> {
    let install = entry.registry.as_ref()?;
    let next = install.update_available.as_ref()?;
    let c = &kit.c;
    let updating = window
        .settings
        .providers
        .updating
        .as_ref()
        .is_some_and(|(_, provider)| *provider == entry.id);
    let button = if updating {
        let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
        Button::new("Updating…")
            .variant(ButtonVariant::Loading)
            .control_size(ControlSize::Small)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(spinner)
                    .child(text("Updating…").font(font).color(ink))
            })
            .build(kit)
            .busy(true)
    } else {
        let provider = entry.id.clone();
        Button::new(format!("Update to v{next}"))
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press(move |window: &mut Window| window.update_provider(provider.clone()))
            .build(kit)
    };
    Some(
        callout(kit, CalloutTone::Info)
            .key(UPDATE_KEY)
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(format!("Update available: v{next}"))
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(format!(
                            "Installed v{} via {}. Working sessions finish their turn on the version they began with.",
                            install.version, install.channel
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                    ),
            )
            .child(button.key(UPDATE_BUTTON_KEY)),
    )
}

/// The Provider's Availability in plain words, with "Re-check" where it is on.
fn availability_card(
    window: &Window,
    entry: &ProviderInventoryEntry,
    enabled: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let words = shown_availability(window, entry, enabled);
    let (fill, border, ink) = match words.tone {
        AvailabilityTone::Ready => (c.success.bg, c.success.border, c.success.fg),
        AvailabilityTone::Warning => (c.warning.bg, c.warning.border, c.warning.fg),
        AvailabilityTone::Unavailable | AvailabilityTone::Failed => {
            (c.danger.bg, c.danger.border, c.danger.fg)
        }
        AvailabilityTone::Checking | AvailabilityTone::Off => {
            (c.layer_02, c.border_muted, c.text_muted)
        }
    };
    let lead = if words.tone == AvailabilityTone::Checking {
        Spinner::new().size(12.0).color(c.text_muted).build(kit)
    } else {
        el().size(7.0, 7.0)
            .radius(3.5)
            .fill(dot_colour(words.tone, kit))
    };
    let mut head = row().w_full().gap(8.0).center_y().child(lead).child(
        text(words.headline.clone())
            .font(kit.ty.small_medium)
            .color(ink)
            .wrap()
            .grow(1.0)
            .min_w(0.0),
    );
    if !matches!(
        words.tone,
        AvailabilityTone::Off | AvailabilityTone::Checking
    ) {
        head = head.child(
            Button::new("Re-check")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(Window::recheck_provider_availability)
                .build(kit)
                .key(RECHECK_KEY),
        );
    }
    let mut card = col()
        .key(AVAILABILITY_KEY)
        .role("group")
        .label("Availability")
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(4.0)
        .radius(kit.radius.md)
        .fill(fill)
        .border(1.0, border)
        .child(head);
    for line in words.detail {
        card = card.child(
            text(line)
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap()
                .pl(15.0),
        );
    }
    card
}

/// A labelled fact in a summary: its label, and its value in monospace.
fn fact(label: &str, value: String, kit: &Kit) -> El {
    fact_in(label, value, kit.ty.mono, kit)
}

/// A labelled fact in a summary whose value is words, not something typed.
fn fact_in_words(label: &str, value: String, kit: &Kit) -> El {
    fact_in(label, value, kit.ty.small, kit)
}

fn fact_in(label: &str, value: String, font: TextStyle, kit: &Kit) -> El {
    row()
        .w_full()
        .gap(10.0)
        .center_y()
        .min_w(0.0)
        .child(
            row().w(110.0).child(
                text(label.to_owned())
                    .font(kit.ty.small)
                    .color(kit.c.text_faint),
            ),
        )
        .child(
            text(value)
                .font(font)
                .color(kit.c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn summary(key: &str, heading: &str, kit: &Kit) -> El {
    col()
        .key(key.to_owned())
        .role("group")
        .label(heading.to_owned())
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(5.0)
        .radius(kit.radius.md)
        .fill(kit.c.layer_02)
        .border(1.0, kit.c.border_muted)
        .child(
            text(heading.to_owned())
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        )
}

/// How an ACP Provider is launched: its command, its arguments and its `env` by key names alone.
fn launch_summary(entry: &ProviderInventoryEntry, kit: &Kit) -> Option<El> {
    let launch = entry.launch.as_ref()?;
    let none = || "None".to_owned();
    let args = if launch.args.is_empty() {
        none()
    } else {
        launch.args.join(" ")
    };
    let env = if launch.env.is_empty() {
        none()
    } else {
        launch.env.join(", ")
    };
    Some(
        summary(LAUNCH_KEY, "How it starts", kit)
            .child(fact("Command", launch.command.clone(), kit))
            .child(fact("Arguments", args, kit))
            .child(fact("Environment", env, kit)),
    )
}

/// What is installed of a Provider from the ACP Registry.
fn install_summary(entry: &ProviderInventoryEntry, kit: &Kit) -> Option<El> {
    let install = entry.registry.as_ref()?;
    let integrity = match install.checksum_verified {
        Some(true) => "Checksum verified",
        Some(false) => "Checksum not published",
        None => "Fetched by its toolchain",
    };
    Some(
        summary(INSTALL_KEY, "Installed from the ACP registry", kit)
            .child(fact("Version", format!("v{}", install.version), kit))
            .child(fact("Channel", install.channel.to_string(), kit))
            .child(fact_in_words("Integrity", integrity.to_owned(), kit)),
    )
}

/// One choice of an Approval Posture as a row draws it.
struct PostureChoice {
    words: String,
    meaning: String,
    spelling: &'static str,
}

/// The Provider's Approval Posture: every Setting of it whose choices carry plain words, each a list of its choices.
fn posture_section(window: &Window, entry: &ProviderInventoryEntry, narrow: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut section = col()
        .key(POSTURE_KEY)
        .role("group")
        .label("Approval posture")
        .w_full()
        .gap(4.0)
        .min_w(0.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    text("Approval posture")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    text("for new sessions")
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        );
    match entry.kind {
        ProviderKind::Acp => {
            let descriptor = AcpProviderSetting::Permissions.descriptor();
            let choices = AcpPermissions::ALL
                .iter()
                .map(|permissions| {
                    let plain = permissions.plain_words();
                    PostureChoice {
                        words: plain.map_or_else(
                            || permissions.as_wire_value().to_owned(),
                            |plain| plain.words.to_owned(),
                        ),
                        meaning: plain
                            .map(|plain| plain.meaning.to_owned())
                            .unwrap_or_default(),
                        spelling: permissions.as_wire_value(),
                    }
                })
                .collect::<Vec<_>>();
            let shown = window
                .settings
                .providers
                .shown_permissions(&entry.id, window);
            let current = AcpPermissions::ALL
                .iter()
                .position(|permissions| *permissions == shown);
            let modified = shown != AcpPermissions::default();
            let provider = entry.id.clone();
            let reset_provider = entry.id.clone();
            section = section.child(posture_setting(
                descriptor.name,
                descriptor.label,
                &choices,
                current,
                modified,
                narrow,
                kit,
                move |window: &mut Window, choice_index: usize| {
                    window.set_acp_permissions(
                        &provider,
                        AcpPermissions::ALL.get(choice_index).copied(),
                    );
                },
                move |window: &mut Window| window.set_acp_permissions(&reset_provider, None),
            ));
        }
        ProviderKind::Native | ProviderKind::Unknown => {
            for descriptor in posture_settings(entry) {
                let SettingValues::Fixed(fixed) = descriptor.values else {
                    continue;
                };
                let choices = fixed
                    .iter()
                    .map(|choice| PostureChoice {
                        words: choice_words(choice),
                        meaning: choice
                            .plain
                            .map(|plain| plain.meaning.to_owned())
                            .unwrap_or_default(),
                        spelling: choice.value,
                    })
                    .collect::<Vec<_>>();
                let current = window
                    .settings
                    .displayed_choice_index(descriptor, window.model.settings());
                let modified = window
                    .settings
                    .row_differs_from_default(descriptor, window.model.settings());
                section = section.child(posture_setting(
                    descriptor.key,
                    descriptor.label,
                    &choices,
                    current,
                    modified,
                    narrow,
                    kit,
                    move |window: &mut Window, choice_index: usize| {
                        window.apply_descriptor_choice(descriptor, choice_index);
                    },
                    move |window: &mut Window| window.reset_descriptor(descriptor),
                ));
                if let Some(error) = window.settings.errors.get(descriptor.key) {
                    section = section.child(
                        text(*error)
                            .font(kit.ty.small)
                            .color(c.danger.fg)
                            .wrap()
                            .px(8.0),
                    );
                }
            }
        }
    }
    section
}

/// A Native Provider's Settings whose every choice carries plain words: its Approval Posture.
fn posture_settings(entry: &ProviderInventoryEntry) -> Vec<&'static SettingDescriptor> {
    provider_settings(&entry.id)
        .into_iter()
        .filter(|descriptor| {
            matches!(descriptor.values, SettingValues::Fixed(choices)
                if !choices.is_empty() && choices.iter().all(|choice| choice.plain.is_some()))
        })
        .collect()
}

/// Every other Setting configuring a Native Provider, which takes fixed values: Codex's "Reasoning summary".
fn other_settings(entry: &ProviderInventoryEntry) -> Vec<&'static SettingDescriptor> {
    if entry.kind != ProviderKind::Native {
        return Vec::new();
    }
    provider_settings(&entry.id)
        .into_iter()
        .filter(|descriptor| {
            matches!(descriptor.values, SettingValues::Fixed(choices)
                if !choices.is_empty() && choices.iter().any(|choice| choice.plain.is_none()))
        })
        .collect()
}

/// One Approval Posture Setting: its label, "Reset" where it has left its default, and a row per choice of the
/// choice's plain words, what it means and its Config Document spelling. Below the two-column floor each choice
/// takes two lines, the meaning wrapped beneath.
#[allow(clippy::too_many_arguments)]
fn posture_setting(
    setting: &str,
    label: &str,
    choices: &[PostureChoice],
    current: Option<usize>,
    modified: bool,
    narrow: bool,
    kit: &Kit,
    choose: impl Fn(&mut Window, usize) + Clone + 'static,
    reset: impl Fn(&mut Window) + 'static,
) -> El {
    let c = &kit.c;
    let mut head = row().w_full().gap(6.0).center_y().px(8.0).pt(4.0);
    if modified {
        head = head.child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent));
    }
    head = head.child(
        text(label.to_owned())
            .font(kit.ty.small)
            .color(c.text_faint),
    );
    if modified {
        head = head.child(el().grow(1.0)).child(
            Button::new("Reset")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(reset)
                .build(kit)
                .key(setting_reset_key(setting)),
        );
    }
    let mut group = col()
        .role("radiogroup")
        .label(label.to_owned())
        .w_full()
        .gap(2.0)
        .child(head);
    for (index, choice) in choices.iter().enumerate() {
        let on = current == Some(index);
        let mark = row().w(16.0).justify_center().child(if on {
            icon(kit.glyph.check_small, 12.0).color(c.icon_base)
        } else {
            el()
        });
        let spelling = text(choice.spelling)
            .key(posture_spelling_key(setting, index))
            .font(kit.ty.mono)
            .color(c.text_faint);
        let choose = choose.clone();
        let base = if narrow {
            col()
                .gap(2.0)
                .py(5.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(mark)
                        .child(
                            text(choice.words.clone())
                                .font(kit.ty.ui)
                                .color(c.text_base)
                                .grow(1.0)
                                .min_w(0.0),
                        )
                        .child(spelling),
                )
                .child(
                    text(choice.meaning.clone())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .pl(24.0),
                )
        } else {
            row()
                .min_h(28.0)
                .py(4.0)
                .gap(8.0)
                .center_y()
                .child(mark)
                .child(
                    row().w(150.0).child(
                        text(choice.words.clone())
                            .font(kit.ty.ui)
                            .color(c.text_base)
                            .truncate()
                            .min_w(0.0),
                    ),
                )
                .child(
                    row().grow(1.0).shrink().min_w(0.0).child(
                        text(choice.meaning.clone())
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .truncate()
                            .min_w(0.0),
                    ),
                )
                .child(spelling)
        };
        let item = base
            .key(posture_choice_key(setting, index))
            .role("radio")
            .label(choice.words.clone())
            .description(choice.meaning.clone())
            .checked(on)
            .w_full()
            .px(8.0)
            .radius(kit.radius.sm)
            .cursor(Cursor::Pointer)
            .on_press(move |window: &mut Window| choose(window, index));
        group = group.child(if on {
            item.fill(c.layer_02)
        } else {
            kit.interactive(item)
        });
    }
    group
}

/// A Provider Setting with no plain words, such as Codex's "Reasoning summary": a button per choice, with "Reset"
/// where it has left its default.
fn segmented_setting(window: &Window, descriptor: &'static SettingDescriptor, kit: &Kit) -> El {
    let c = &kit.c;
    let SettingValues::Fixed(choices) = descriptor.values else {
        return el();
    };
    let current = window
        .settings
        .displayed_choice_index(descriptor, window.model.settings());
    let modified = window
        .settings
        .row_differs_from_default(descriptor, window.model.settings());
    let mut head = row().w_full().gap(6.0).center_y();
    if modified {
        head = head.child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent));
    }
    head = head.child(
        text(descriptor.label)
            .font(kit.ty.small_medium)
            .color(c.text_muted),
    );
    if modified {
        head = head.child(el().grow(1.0)).child(
            Button::new("Reset")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(move |window: &mut Window| window.reset_descriptor(descriptor))
                .build(kit)
                .key(setting_reset_key(descriptor.key)),
        );
    }
    let mut buttons = row()
        .role("radiogroup")
        .label(descriptor.label)
        .gap(4.0)
        .center_y();
    for (index, choice) in choices.iter().enumerate() {
        let on = current == Some(index);
        buttons = buttons.child(
            Button::new(choice_words(choice))
                .variant(if on {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Outline
                })
                .control_size(ControlSize::Mini)
                .on_press(move |window: &mut Window| {
                    window.apply_descriptor_choice(descriptor, index);
                })
                .build(kit)
                .key(posture_choice_key(descriptor.key, index)),
        );
    }
    let mut block = col()
        .w_full()
        .gap(6.0)
        .pt(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(head)
        .child(
            text(descriptor.description)
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
        )
        .child(buttons);
    if let Some(error) = window.settings.errors.get(descriptor.key) {
        block = block.child(text(*error).font(kit.ty.small).color(c.danger.fg).wrap());
    }
    block
}

/// What edits or removes an ACP Provider the user chose.
fn lifecycle_actions(entry: &ProviderInventoryEntry, kit: &Kit) -> Option<El> {
    let removal = provider_management::removal(entry)?;
    let mut actions = row()
        .w_full()
        .pt(10.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted);
    if entry.source == ProviderSource::Manual {
        let provider = entry.id.clone();
        actions = actions.child(
            Button::new("Edit configuration…")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.open_providers_subview(
                        ProvidersSubview::ManualForm {
                            editing: Some(provider.clone()),
                        },
                        tx,
                    );
                })
                .build(kit)
                .key(EDIT_KEY),
        );
    }
    let provider = entry.id.clone();
    let name = entry.display_name.clone();
    actions = actions.child(el().grow(1.0)).child(
        Button::new(format!("{}…", removal.kind.action()))
            .variant(ButtonVariant::Danger)
            .control_size(ControlSize::Small)
            .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                window.open_provider_removal(provider.clone(), name.clone(), removal.clone(), tx);
            })
            .build(kit)
            .key(REMOVE_KEY),
    );
    Some(actions)
}

/// The footer on the Providers tab: the note of what is changed in the TUI, or why the last check failed, beside the
/// checks it offers.
pub(crate) fn footer(window: &Window, kit: &Kit, note: &'static str) -> El {
    let c = &kit.c;
    let view = &window.settings.providers;
    let lead = match &view.foot_failure {
        Some(failure) => text(failure.clone())
            .key(FOOT_NOTE_KEY)
            .role("status")
            .live_region(LiveRegion::Polite)
            .font(kit.ty.small)
            .color(c.danger.fg),
        None => text(note)
            .key(FOOT_NOTE_KEY)
            .font(kit.ty.small)
            .color(c.text_muted),
    };
    row()
        .key(super::SETTINGS_FOOT_KEY)
        .w_full()
        .h(FOOTER_HEIGHT)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(lead.truncate().grow(1.0).shrink().min_w(0.0))
        .child(
            Button::new(if view.checking_updates.is_some() {
                CHECKING_FOR_UPDATES
            } else {
                CHECK_FOR_UPDATES
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(view.checking_updates.is_some())
            .on_press(Window::check_provider_updates)
            .build(kit)
            .key(CHECK_UPDATES_KEY),
        )
        .child(
            Button::new(if view.rechecking.is_some() {
                RECHECKING_AVAILABILITY
            } else {
                RECHECK_AVAILABILITY
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(view.rechecking.is_some())
            .on_press(Window::recheck_provider_availability)
            .build(kit)
            .key(RECHECK_ALL_KEY),
        )
}

/// What a subview draws inside the sheet. The ACP Registry browser and the form defining an ACP Provider by hand
/// are not yet drawn here (jake-tucker/shaman#936): until they are, each says where to do it for now.
fn subview_body(window: &Window, kit: &Kit, geometry: Geometry) -> El {
    let c = &kit.c;
    let words = match &window.settings.providers.subview {
        ProvidersSubview::Registry => {
            "Browsing the ACP registry here is coming soon. Until then, install from the Providers tab of Shaman's TUI."
        }
        ProvidersSubview::ManualForm { .. } => {
            "Defining an ACP provider by hand here is coming soon. Until then, use the Providers tab of Shaman's TUI."
        }
        ProvidersSubview::Detail => "",
    };
    col()
        .key(SUBVIEW_KEY)
        .w_full()
        .h(geometry.body_height + FOOTER_HEIGHT)
        .min_h(0.0)
        .padding(40.0)
        .center()
        .child(
            text(words)
                .font(kit.ty.ui)
                .color(c.text_muted)
                .wrap()
                .max_w(460.0),
        )
}

/// The breadcrumb header a subview stands under: `← Providers / <subview>`.
pub(crate) fn breadcrumb(window: &Window, kit: &Kit, close: El) -> El {
    let c = &kit.c;
    let title_font = TextStyle { ..kit.ty.ui_medium }.lh(18.0);
    row()
        .key(super::SETTINGS_HEADER_KEY)
        .w_full()
        .h(HEADER_HEIGHT)
        .px(16.0)
        .center_y()
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            Button::new("← Providers")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press_tx(|window: &mut Window, tx: &mut Tx| {
                    window.leave_providers_subview(tx);
                })
                .build(kit)
                .key(super::SETTINGS_BACK_KEY),
        )
        .child(text("/").font(kit.ty.small).color(c.text_faint))
        .child(
            text(window.settings.providers.subview.title())
                .key(super::SETTINGS_TITLE_KEY)
                .font(title_font)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .child(el().grow(1.0))
        .child(close)
}
