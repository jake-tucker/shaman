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
//! The ACP Registry browser ([`registry`]) and the form defining an ACP Provider by hand ([`manual`]) open inside the
//! sheet as a [`ProvidersSubview`], under a `← Providers / <subview>` breadcrumb that `Esc` steps back from before it
//! closes the sheet: no dialog stands over another.
//!
//! What a reader does here that a key or a plugin may ask too runs through a semantic command
//! ([`Window::run_providers_command`]): turning the Provider in focus on or off, the two checks, opening either
//! subview and stepping back out of it, and what each subview's buttons do.

use std::collections::HashMap;

use rune::{
    Cursor, El, Key as RuneKey, KeyEvent, LiveRegion, ScrollSpec, TextStyle, Tx, col, el, icon,
    row, text,
};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, Spinner, Switch};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::provider_management::{
    self, AvailabilityTone, ProviderGroup, ProvidersListed,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    AcpPermissions, EffectiveSettings, ProviderId, ProviderInventory, ProviderInventoryEntry,
    ProviderKind, ProviderSource, SettingMutation,
    settings::{AcpProviderSetting, SettingDescriptor, SettingValues},
};

use super::{
    FOOTER_HEIGHT, HEADER_HEIGHT, SAVE_FAILED_MESSAGE, SETTINGS_FOOT_NOTE_KEY, choice_words,
};
use crate::chords::{ListStep, list_step};
use crate::composer::bare;
use crate::icons;
use crate::run::Ask;
use crate::run::own::{
    CatalogRead, OwnAnswer, OwnRequest, ProviderFailure, ProvidersAnswer, ProvidersRequest,
};
use crate::window::Window;

pub(crate) mod manual;
pub(crate) mod registry;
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
pub(crate) const UPDATE_CONFIRM_KEY: &str = "settings-provider-update-confirm";
pub(crate) const UPDATE_CANCEL_KEY: &str = "settings-provider-update-cancel";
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
pub(crate) const REFRESH_FAILED_KEY: &str = "settings-providers-refresh-failed";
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

/// Element key of one choice of a Provider Setting: `setting` names the Setting the choices are of.
pub(crate) fn setting_choice_key(setting: &str, choice_index: usize) -> String {
    format!("settings-provider-choice-{setting}-{choice_index}")
}

/// Element key of a Provider Setting's "Reset".
pub(crate) fn setting_reset_key(setting: &str) -> String {
    format!("settings-provider-reset-{setting}")
}

/// Element key of a Provider Setting's spelling beside one choice.
pub(crate) fn setting_spelling_key(setting: &str, choice_index: usize) -> String {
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

/// Which of a Provider's Settings a change in flight is of, so a change of one leaves another's in flight alone.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum PendingSetting {
    Enabled,
    Permissions,
}

impl PendingChange {
    fn setting(self) -> PendingSetting {
        match self {
            Self::Enabled(_) => PendingSetting::Enabled,
            Self::Permissions(_) => PendingSetting::Permissions,
        }
    }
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

/// What the footer says in place of its note, after a check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FootNotice {
    /// A check that went through, with something to say of it.
    Note(String),
    /// A check that failed.
    Failure(String),
}

/// What the window holds of the Providers tab.
#[derive(Clone, Debug)]
pub(crate) struct ProvidersView {
    pub(crate) inventory: Option<ProviderInventory>,
    /// The read in flight, while one is.
    pub(crate) reading: Option<u64>,
    /// Whether another read is owed once the one in flight answers: something the Server pushed, or an act's
    /// answer, landed while it ran. Never more than one read is in flight and one owed.
    read_owed: bool,
    pub(crate) read_failure: Option<String>,
    selected: Option<ProviderId>,
    pub(crate) subview: ProvidersSubview,
    checking_updates: Option<u64>,
    pub(crate) rechecking: Option<u64>,
    pub(crate) foot_notice: Option<FootNotice>,
    /// Updates asked from a Provider's detail: each reads the ACP Registry's catalog first, and asks the reader's word
    /// before installing what the ACP Registry quarantined.
    updates: provider_management::DetailsUpdates<u64>,
    /// A note left on one Provider by the last change made to it: what draining it left, or why it failed.
    notice: Option<(ProviderId, String)>,
    pub(crate) removal: Option<RemovalDialog>,
    /// The ACP Registry browser's state, kept while the reader steps back to the Providers.
    pub(crate) registry: registry::RegistryBrowser,
    /// The form defining an ACP Provider by hand, while it is open.
    pub(crate) manual: Option<manual::ManualForm>,
    /// What Rune edits where a field of the form it names is gone; secure, and read by nothing.
    stray_edit: rune::TextEdit,
    /// Setting changes in flight, by Provider and Setting, each with the Setting request it awaits; and the Provider
    /// whose last change failed.
    pending: HashMap<(ProviderId, PendingSetting), (u64, PendingChange)>,
    failed: Option<ProviderId>,
    next_request_id: u64,
}

impl Default for ProvidersView {
    fn default() -> Self {
        Self {
            inventory: None,
            reading: None,
            read_owed: false,
            read_failure: None,
            selected: None,
            subview: ProvidersSubview::Detail,
            checking_updates: None,
            rechecking: None,
            foot_notice: None,
            updates: provider_management::DetailsUpdates::default(),
            notice: None,
            removal: None,
            registry: registry::RegistryBrowser::default(),
            manual: None,
            stray_edit: manual::secret(""),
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

    /// The read of the Providers to ask now: one, where none is in flight, and else none, the one in flight owing
    /// another as it answers.
    pub(crate) fn begin_read(&mut self) -> Option<Ask> {
        if self.reading.is_some() {
            self.read_owed = true;
            return None;
        }
        let request_id = self.take_request_id();
        self.reading = Some(request_id);
        Some(providers_ask(ProvidersRequest::Read { request_id }))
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

    /// Forgets what is open as the sheet shuts or opens: the subview, the manual form and every secret it held, and
    /// what the last acts said. The inventory last read stays to show while the next read runs, and what the ACP
    /// Registry browser has in flight goes on, to be taken as it answers.
    pub(crate) fn shut(&mut self) {
        self.reading = None;
        self.read_owed = false;
        self.checking_updates = None;
        self.rechecking = None;
        self.updates.clear();
        self.foot_notice = None;
        self.notice = None;
        self.removal = None;
        self.registry.shut();
        self.pending.clear();
        self.failed = None;
        self.leave_subview();
    }

    /// Forgets everything in flight and open, as the Server is attached again and nothing asked of the one before
    /// will answer; the inventory and the ACP Registry last read stay to show while the next reads run.
    pub(crate) fn clear_transient(&mut self) {
        self.shut();
        self.registry.clear_transient();
    }

    /// Shows the master-detail again, the manual form going with whatever it held.
    pub(crate) fn leave_subview(&mut self) {
        self.subview = ProvidersSubview::Detail;
        self.manual = None;
    }

    /// Takes `inventory` as read, keeping the Provider chosen where it is still listed.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose(&mut self, inventory: ProviderInventory, selected: Option<&str>) {
        self.inventory = Some(inventory);
        self.selected = selected.map(ProviderId::new);
    }

    /// Opens the manual form, for a scene: a new definition, or the one of `editing` in the inventory posed.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_manual_form(&mut self, editing: Option<ProviderId>) {
        let form = manual::ManualForm::opening(self.inventory.as_ref(), editing.as_ref())
            .expect("the inventory posed defines the provider by hand");
        self.manual = Some(form);
        self.subview = ProvidersSubview::ManualForm { editing };
    }

    /// Asks the reader whether to update `provider` to what the ACP Registry quarantined for `reason`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_update_question(
        &mut self,
        provider: &str,
        question: provider_management::UpdateQuestion,
    ) {
        self.updates.ask(&ProviderId::new(provider), question);
    }

    /// Notes `note` on `provider`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_notice(&mut self, provider: &str, note: &str) {
        self.notice = Some((ProviderId::new(provider), note.to_owned()));
    }

    /// Settles the Setting change `request_id` was, where it was one of this tab's, keeping the Provider's error
    /// where `failed`. Answers whether it was.
    pub(crate) fn settle_setting(&mut self, request_id: u64, failed: bool) -> bool {
        let Some(key) = self
            .pending
            .iter()
            .find_map(|(key, (id, _))| (*id == request_id).then(|| key.clone()))
        else {
            return false;
        };
        self.pending.remove(&key);
        let (provider, _) = key;
        if failed {
            self.failed = Some(provider);
        } else if self.failed.as_ref() == Some(&provider)
            && !self.pending.keys().any(|(pending, _)| *pending == provider)
        {
            self.failed = None;
        }
        true
    }

    /// Whether `entry` is on as shown now: a change in flight, else the Settings, else the inventory.
    pub(crate) fn shown_enabled(
        &self,
        entry: &ProviderInventoryEntry,
        settings: &EffectiveSettings,
    ) -> bool {
        match self
            .pending
            .get(&(entry.id.clone(), PendingSetting::Enabled))
        {
            Some((_, PendingChange::Enabled(on))) => *on,
            _ => provider_management::enabled_in(entry, settings),
        }
    }

    /// An ACP Provider's Approval Posture as shown now.
    fn shown_permissions(
        &self,
        provider: &ProviderId,
        settings: &EffectiveSettings,
    ) -> AcpPermissions {
        match self
            .pending
            .get(&(provider.clone(), PendingSetting::Permissions))
        {
            Some((_, PendingChange::Permissions(permissions))) => *permissions,
            _ => settings.acp_permissions(provider),
        }
    }

    /// How `entry`'s Availability reads as shown now.
    fn shown_availability(
        &self,
        entry: &ProviderInventoryEntry,
        settings: &EffectiveSettings,
    ) -> provider_management::AvailabilityWords {
        provider_management::shown_availability(
            entry,
            self.shown_enabled(entry, settings),
            self.rechecking.is_some(),
        )
    }

    /// The Provider whose last enablement or posture save failed, if any.
    pub(crate) fn failed_provider(&self) -> Option<&ProviderId> {
        self.failed.as_ref()
    }

    /// Whether no provider enablement toggle is currently in flight.
    pub(crate) fn pending_toggles_empty(&self) -> bool {
        !self
            .pending
            .keys()
            .any(|(_, setting)| *setting == PendingSetting::Enabled)
    }

    /// Whether an enablement toggle for `provider` is currently in flight.
    pub(crate) fn is_toggling(&self, provider: &ProviderId) -> bool {
        self.pending
            .contains_key(&(provider.clone(), PendingSetting::Enabled))
    }
}

impl Window {
    /// Asks for the Providers afresh, or, where a read is in flight, has it owe another.
    pub(crate) fn read_providers(&mut self) {
        let asks = self.settings.providers.begin_read().into_iter().collect();
        self.reply(asks);
    }

    /// Whether the Providers tab or onboarding is on show, so what the Server pushes about its Providers is read again.
    pub(crate) fn providers_shown(&self) -> bool {
        (self.settings.is_open() && self.settings.tab == super::SettingsTab::Providers)
            || self.onboarding.is_open()
    }

    /// The asks owed after the Server pushed its Settings or its Model Catalog: the Providers read again, where they
    /// are on show.
    pub(crate) fn providers_follow_push(&mut self) -> Vec<Ask> {
        if !self.providers_shown() {
            return Vec::new();
        }
        self.settings.providers.begin_read().into_iter().collect()
    }

    /// Answers the Providers tab's semantic commands: turning the Provider in focus on or off, the two checks, opening
    /// either subview and stepping back out of it, and, while a subview is open, its own. Answers whether `command`
    /// was one of them and did anything.
    pub(crate) fn run_providers_command(
        &mut self,
        command: SemanticCommandId,
        tx: &mut Tx,
    ) -> bool {
        self.run_providers_command_on(command, ProvidersSubject::Focus, tx)
    }

    /// [`Self::run_providers_command`] on `subject`: the channel, argument or variable a control names, where it
    /// names one beyond what is in focus.
    pub(crate) fn run_providers_command_on(
        &mut self,
        command: SemanticCommandId,
        subject: ProvidersSubject,
        tx: &mut Tx,
    ) -> bool {
        if !self.providers_shown() {
            return false;
        }
        match command {
            SemanticCommandId::SettingsProviderToggle => {
                self.toggle_selected_provider();
                true
            }
            SemanticCommandId::SettingsProvidersRecheck => {
                self.recheck_provider_availability();
                true
            }
            SemanticCommandId::SettingsProvidersCheckUpdates => {
                self.check_provider_updates();
                true
            }
            SemanticCommandId::SettingsProviderUpdate
                if self.settings.providers.subview == ProvidersSubview::Detail =>
            {
                self.update_selected_provider(tx);
                true
            }
            SemanticCommandId::SettingsProviderUpdateCancel
                if self.settings.providers.subview == ProvidersSubview::Detail =>
            {
                self.cancel_selected_update(tx);
                true
            }
            SemanticCommandId::SettingsProviderLeave => self.leave_providers_subview(tx),
            SemanticCommandId::SettingsProvidersBrowseRegistry => {
                self.open_registry_browser(tx);
                true
            }
            SemanticCommandId::SettingsProvidersAddManual => {
                self.open_manual_form(None, tx);
                true
            }
            command => match self.settings.providers.subview {
                ProvidersSubview::Registry => self.run_registry_command(command, subject),
                ProvidersSubview::ManualForm { .. } => {
                    self.run_manual_form_command(command, subject, tx)
                }
                ProvidersSubview::Detail => false,
            },
        }
    }

    /// Takes the answer to one of the window's own requests, answering the asks it owes: most read the Providers
    /// again, and what the ACP Registry browser and the manual form asked is theirs to take.
    pub(crate) fn take_own(&mut self, tx: &mut Tx, answer: OwnAnswer) -> Vec<Ask> {
        let answer = match answer {
            OwnAnswer::Providers(answer) => answer,
            OwnAnswer::MarkedOnboarded { request_id, result } => {
                self.onboarding_mark_answered(request_id, result);
                return Vec::new();
            }
        };
        match answer {
            ProvidersAnswer::RegistryRead { request_id, result } => {
                if let Some(asks) = self.take_update_catalog(tx, request_id, &result) {
                    return asks;
                }
                self.take_registry_read(request_id, result)
            }
            ProvidersAnswer::Installed {
                request_id,
                provider,
                result,
            } => {
                self.take_registry_install(tx, request_id, provider, registry::install_note(result))
            }
            ProvidersAnswer::Updated {
                request_id,
                provider,
                result,
            } if self.registry_update_in_flight(request_id, &provider) => {
                self.take_registry_install(tx, request_id, provider, registry::update_note(result))
            }
            ProvidersAnswer::ManualDefined { request_id, result } => {
                self.take_manual_defined(tx, request_id, result)
            }
            ProvidersAnswer::Read { request_id, result } => {
                let view = &mut self.settings.providers;
                if view.reading != Some(request_id) {
                    return Vec::new();
                }
                view.reading = None;
                match result {
                    Ok(inventory) => {
                        view.updates.forget_withdrawn(&inventory);
                        view.inventory = Some(inventory);
                        view.read_failure = None;
                    }
                    Err(failure) => view.read_failure = Some(failure.message),
                }
                if std::mem::take(&mut view.read_owed) {
                    return view.begin_read().into_iter().collect();
                }
                Vec::new()
            }
            ProvidersAnswer::UpdatesChecked { request_id, result } => {
                let view = &mut self.settings.providers;
                if view.checking_updates != Some(request_id) {
                    return Vec::new();
                }
                view.checking_updates = None;
                view.foot_notice = match result {
                    Ok(read) => {
                        provider_management::updates_checked_words(read == CatalogRead::Stale)
                            .map(|note| FootNotice::Note(note.to_owned()))
                    }
                    Err(failure) => Some(FootNotice::Failure(
                        provider_management::updates_check_failed_words(&failure.message),
                    )),
                };
                view.begin_read().into_iter().collect()
            }
            ProvidersAnswer::AvailabilityRechecked { request_id, result } => {
                let view = &mut self.settings.providers;
                if view.rechecking != Some(request_id) {
                    return Vec::new();
                }
                view.rechecking = None;
                view.foot_notice = result.err().map(|failure| {
                    FootNotice::Failure(provider_management::recheck_failed_words(&failure.message))
                });
                view.begin_read().into_iter().collect()
            }
            ProvidersAnswer::Updated {
                request_id,
                provider,
                result,
            } => {
                let view = &mut self.settings.providers;
                if view.updates.settle(request_id).is_none() {
                    return Vec::new();
                }
                let note = match result {
                    Ok(update) => provider_management::update_words(&update),
                    Err(failure) => provider_management::act_failed_words(
                        provider_management::RegistryAct::Update.verb(),
                        &failure.message,
                        failure.is_conflict(),
                    ),
                };
                tx.announce(note.clone(), LiveRegion::Polite);
                view.notice = Some((provider, note));
                view.begin_read().into_iter().collect()
            }
            ProvidersAnswer::Removed {
                request_id,
                provider,
                result,
            } => {
                let view = &mut self.settings.providers;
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
                        self.focus_providers_list(tx);
                        self.settings.providers.begin_read().into_iter().collect()
                    }
                    // Its line in the dialog is a live region, which says it.
                    Err(failure) => {
                        dialog.failure = Some(failure);
                        Vec::new()
                    }
                }
            }
        }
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

    /// Shows `change` to `provider` at once and asks the Server to make it through `mutation`.
    fn change_provider_setting(
        &mut self,
        provider: &ProviderId,
        change: PendingChange,
        mutation: SettingMutation,
    ) {
        let request_id = self.settings.take_request_id();
        let view = &mut self.settings.providers;
        view.pending
            .insert((provider.clone(), change.setting()), (request_id, change));
        view.failed = None;
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(mutation),
        })]);
    }

    /// Turns `provider` on or off.
    pub(crate) fn set_provider_enabled(&mut self, provider: &ProviderId, on: bool) {
        let listed =
            provider_management::listed_with_natives(self.settings.providers.inventory.as_ref());
        let Some(mutation) = listed
            .iter()
            .find(|(entry, _)| &entry.id == provider)
            .and_then(|(entry, _)| provider_management::enablement_change(entry, on))
        else {
            return;
        };
        self.change_provider_setting(provider, PendingChange::Enabled(on), mutation);
    }

    /// Turns `provider` on where it is off, and off where it is on.
    fn toggle_provider(&mut self, provider: &ProviderId) {
        let view = &self.settings.providers;
        let Some(on) = view
            .inventory
            .as_ref()
            .and_then(|inventory| inventory.entry(provider))
            .map(|entry| view.shown_enabled(entry, self.model.settings()))
        else {
            return;
        };
        self.set_provider_enabled(provider, !on);
    }

    /// Turns the selected Provider on where it is off, and off where it is on.
    fn toggle_selected_provider(&mut self) {
        if let Some(provider) = self
            .settings
            .providers
            .selected_entry()
            .map(|entry| entry.id.clone())
        {
            self.toggle_provider(&provider);
        }
    }

    /// Pins an ACP Provider's Approval Posture to `permissions`, or takes the pin out where `permissions` is none.
    fn set_acp_permissions(&mut self, provider: &ProviderId, permissions: Option<AcpPermissions>) {
        let shown = self
            .settings
            .providers
            .shown_permissions(provider, self.model.settings());
        if Some(shown) == permissions {
            return;
        }
        let mutation = match permissions {
            Some(permissions) => provider_management::acp_permissions_change(provider, permissions),
            None => provider_management::acp_permissions_reset(provider),
        };
        self.change_provider_setting(
            provider,
            PendingChange::Permissions(permissions.unwrap_or_default()),
            mutation,
        );
    }

    /// Asks the Server to look at what the ACP Registry offers now, which the Providers are then read against.
    pub(crate) fn check_provider_updates(&mut self) {
        if self.settings.providers.checking_updates.is_some() {
            return;
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.checking_updates = Some(request_id);
        self.settings.providers.foot_notice = None;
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
        self.settings.providers.foot_notice = None;
        self.reply(vec![providers_ask(ProvidersRequest::RecheckAvailability {
            request_id,
        })]);
    }

    /// Updates the selected Provider to what the ACP Registry offers now, where it offers an update: the catalog is
    /// read first, to learn whether anything stands in the way; where the reader is being asked, this is their word,
    /// and it updates.
    fn update_selected_provider(&mut self, tx: &mut Tx) {
        let view = &mut self.settings.providers;
        let Some(entry) = view.selected_entry().cloned() else {
            return;
        };
        let request_id = view.take_request_id();
        let step = view.updates.press(&entry, request_id);
        if step != provider_management::UpdateStep::Nothing {
            view.notice = None;
        }
        self.take_update_step(tx, entry.id, step);
    }

    /// Takes back the question updating the selected Provider asks, focusing what asked it again.
    fn cancel_selected_update(&mut self, tx: &mut Tx) {
        let view = &mut self.settings.providers;
        if let Some(provider) = view.selected_entry().map(|entry| entry.id.clone()) {
            view.updates.cancel(&provider);
            tx.focus_when_shown(UPDATE_BUTTON_KEY, false);
        }
    }

    /// Asks what `step` of updating `provider` asks: the catalog read, or the update itself. Where the reader is asked,
    /// focus goes to "Cancel", so no press meant for something else updates; where the catalog could not be read, it
    /// says so on the Provider.
    fn take_update_step(
        &mut self,
        tx: &mut Tx,
        provider: ProviderId,
        step: provider_management::UpdateStep<u64>,
    ) {
        use provider_management::UpdateStep;
        let request = match step {
            UpdateStep::ReadCatalog(request_id) => ProvidersRequest::ReadRegistry {
                request_id,
                refresh: false,
            },
            UpdateStep::Update(request_id) => ProvidersRequest::Update {
                request_id,
                provider,
                channel: None,
            },
            UpdateStep::Asking => {
                tx.focus_when_shown(UPDATE_CANCEL_KEY, false);
                return;
            }
            UpdateStep::Failed(note) => {
                tx.announce(note.clone(), LiveRegion::Assertive);
                self.settings.providers.notice = Some((provider, note));
                return;
            }
            UpdateStep::Nothing => return,
        };
        self.reply(vec![providers_ask(request)]);
    }

    /// Takes the answer to a read of the ACP Registry, where an update asked from a Provider's detail asked it: updates
    /// where nothing stands in the way, and else asks the reader. Answers none where it was not one of these.
    fn take_update_catalog(
        &mut self,
        tx: &mut Tx,
        request_id: u64,
        result: &Result<shaman_protocol::RegistryCatalog, ProviderFailure>,
    ) -> Option<Vec<Ask>> {
        let view = &mut self.settings.providers;
        let update_request = view.take_request_id();
        let (provider, step) = view.updates.take_catalog(
            request_id,
            result.as_ref().map_err(|failure| failure.message.as_str()),
            update_request,
        )?;
        self.take_update_step(tx, provider, step);
        Some(Vec::new())
    }

    /// Opens `subview` inside the sheet or onboarding flow.
    pub(crate) fn open_providers_subview(&mut self, subview: ProvidersSubview, tx: &mut Tx) {
        self.settings.providers.subview = subview;
        let back_key = if self.onboarding.is_open() {
            crate::onboarding::REGISTRY_BACK_KEY
        } else {
            super::SETTINGS_BACK_KEY
        };
        tx.focus_when_shown(back_key, false);
    }

    /// Steps back from a subview to the Providers, answering whether there was one to step back from. The manual form
    /// goes with it, and the secrets it held; what the ACP Registry browser has under way goes on.
    pub(crate) fn leave_providers_subview(&mut self, tx: &mut Tx) -> bool {
        let was = std::mem::take(&mut self.settings.providers.subview);
        self.settings.providers.leave_subview();
        if was == ProvidersSubview::Detail {
            return false;
        }
        if self.onboarding.is_open() {
            tx.focus_when_shown(crate::onboarding::BROWSE_REGISTRY_KEY, false);
        } else {
            self.focus_providers_list(tx);
        }
        true
    }
}

fn providers_ask(request: ProvidersRequest) -> Ask {
    Ask::Own(OwnRequest::Providers(request))
}

/// A handler pressing that runs `command`, as a key bound to it would.
fn runs(command: SemanticCommandId) -> impl Fn(&mut Window, &mut Tx) + 'static {
    runs_on(command, ProvidersSubject::Focus)
}

/// A handler pressing that runs `command` on `subject`, as a plugin naming it would.
fn runs_on(
    command: SemanticCommandId,
    subject: ProvidersSubject,
) -> impl Fn(&mut Window, &mut Tx) + 'static {
    move |window: &mut Window, tx: &mut Tx| {
        window.run_providers_command_on(command, subject, tx);
    }
}

/// What a command of the Providers tab acts on: what is selected or in focus, or what the control running it names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProvidersSubject {
    Focus,
    /// A channel of the ACP Registry entry selected.
    Channel(shaman_protocol::AcpChannel),
    /// A row of the manual form's arguments.
    Argument(usize),
    /// A row of the manual form's environment.
    Variable(usize),
}

/// The list's keys: `↑`/`↓` (`⌃P`/`⌃N` on a Mac) move the selection and `Space` turns the selected Provider on or off.
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.step_provider(step, tx);
        return true;
    }
    if is_space(ev) {
        if !tx.key_repeat() {
            window.run_providers_command(SemanticCommandId::SettingsProviderToggle, tx);
        }
        return true;
    }
    false
}

/// Whether `ev` is `Space` with no modifier.
fn is_space(ev: &KeyEvent) -> bool {
    bare(ev.mods) && matches!(&ev.key, RuneKey::Text(text) if text == " ")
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
    match view.subview {
        ProvidersSubview::Detail => {}
        ProvidersSubview::Registry => return registry::body(window, kit, geometry),
        ProvidersSubview::ManualForm { .. } => return manual::body(window, kit, geometry),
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
                    text(provider_management::read_failed_words(failure, false))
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
    if let Some(failure) = &view.read_failure {
        // The list last read stays; that it could not be read again is said quietly above it.
        rows = rows.child(
            text(provider_management::read_failed_words(failure, true))
                .key(REFRESH_FAILED_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap()
                .px(8.0)
                .pb(4.0),
        );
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
    let settings = window.model.settings();
    let enabled = view.shown_enabled(entry, settings);
    let availability = view.shown_availability(entry, settings);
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
                .on_press_tx(runs(SemanticCommandId::SettingsProvidersBrowseRegistry))
                .build(kit)
                .key(BROWSE_KEY)
                .grid_cell(0)
                .w_full(),
        )
        .child(
            Button::new(ADD_MANUAL)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press_tx(runs(SemanticCommandId::SettingsProvidersAddManual))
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
    let enabled = view.shown_enabled(entry, window.model.settings());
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
    content = content.child(availability_card(window, entry, kit));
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
        .is_some_and(provider_management::checksum_unverified)
    {
        source = source.child(
            Badge::new(crate::controls::sentence_case(
                provider_management::UNVERIFIED_CHECKSUM,
            ))
            .variant(BadgeVariant::Subtle)
            .build(kit),
        );
    }
    let id = entry.id.clone();
    let switch = Switch::new(enabled)
        .label(format!("Turn on {}", entry.display_name))
        .hide_label()
        .on_toggle(move |window: &mut Window| window.toggle_provider(&id))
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
    if let Some(reverts) =
        provider_management::removal(entry).and_then(|removal| removal.reverts_note())
    {
        words = words.child(text(reverts).font(kit.ty.small).color(c.text_muted).wrap());
    }
    Some(
        callout(kit, CalloutTone::Neutral)
            .key(SHADOWED_KEY)
            .child(words),
    )
}

/// The update the ACP Registry offers, with what updates to it; or, where the ACP Registry quarantined what it
/// installs, the question asked before it does, in its place.
fn update_callout(window: &Window, entry: &ProviderInventoryEntry, kit: &Kit) -> Option<El> {
    let install = entry.registry.as_ref()?;
    let next = install.update_available.as_ref()?;
    let c = &kit.c;
    let updates = &window.settings.providers.updates;
    if let Some(question) = updates.question(entry) {
        return Some(update_question(question, kit));
    }
    let update = provider_management::RegistryAct::Update;
    let button = if updates.is_running(&entry.id) {
        crate::controls::busy_button(update.running(), ControlSize::Small, kit)
    } else {
        Button::new(format!("Update to v{next}"))
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .on_press_tx(runs(SemanticCommandId::SettingsProviderUpdate))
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

/// What asks before an update goes ahead: why it asks, and the reader's word.
fn update_question(question: &provider_management::UpdateQuestion, kit: &Kit) -> El {
    let update = provider_management::RegistryAct::Update;
    confirm_box(
        ConfirmBox {
            key: UPDATE_KEY,
            title: update.confirm_title(),
            reasons: question.reasons(),
            advice: question.advice(),
            action: update.confirm_action(),
            cancel: (
                UPDATE_CANCEL_KEY,
                SemanticCommandId::SettingsProviderUpdateCancel,
            ),
            confirm: (
                UPDATE_CONFIRM_KEY,
                SemanticCommandId::SettingsProviderUpdate,
            ),
        },
        kit,
    )
}

/// The question an install or update asks before it goes ahead, where the ACP Registry quarantined what it installs
/// or could not be reached to say: in the place of the button that asked it.
pub(crate) struct ConfirmBox {
    pub(crate) key: &'static str,
    pub(crate) title: &'static str,
    /// Why it asks, a line each.
    pub(crate) reasons: Vec<String>,
    pub(crate) advice: &'static str,
    /// What answers it yes.
    pub(crate) action: &'static str,
    /// The keys and commands of "Cancel" and of what answers yes.
    pub(crate) cancel: (&'static str, SemanticCommandId),
    pub(crate) confirm: (&'static str, SemanticCommandId),
}

/// `question`, drawn: a danger box whose title names it, why it asks and what it counsels, then "Cancel" before what
/// answers yes.
pub(crate) fn confirm_box(question: ConfirmBox, kit: &Kit) -> El {
    let c = &kit.c;
    let mut body = registry::note_box(c.danger.bg, c.danger.border, kit)
        .key(question.key)
        .role("group")
        .label(question.title)
        .gap(8.0)
        .child(
            text(question.title)
                .font(kit.ty.ui_medium)
                .color(c.danger.fg),
        );
    for reason in question.reasons {
        body = body.child(text(reason).font(kit.ty.small).color(c.text_base).wrap());
    }
    body.child(
        text(question.advice)
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap(),
    )
    .child(
        row()
            .gap(8.0)
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press_tx(runs(question.cancel.1))
                    .build(kit)
                    .key(question.cancel.0),
            )
            .child(
                Button::new(question.action)
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .on_press_tx(runs(question.confirm.1))
                    .build(kit)
                    .key(question.confirm.0),
            ),
    )
}

/// The Provider's Availability in plain words, with "Re-check" where it is on.
fn availability_card(window: &Window, entry: &ProviderInventoryEntry, kit: &Kit) -> El {
    let c = &kit.c;
    let words = window
        .settings
        .providers
        .shown_availability(entry, window.model.settings());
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
                .on_press_tx(runs(SemanticCommandId::SettingsProvidersRecheck))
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
    let integrity = provider_management::integrity_words(install);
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

/// One Setting of an Approval Posture as a list of its choices draws it.
struct PostureSetting {
    /// The Setting's key, or for an ACP Provider its name beneath `provider.<id>`.
    key: &'static str,
    label: &'static str,
    choices: Vec<PostureChoice>,
    current: Option<usize>,
    modified: bool,
}

/// The Provider's Approval Posture: each Setting of it, a list of its choices.
fn posture_section(window: &Window, entry: &ProviderInventoryEntry, narrow: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let settings = window.model.settings();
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
            let shown = window
                .settings
                .providers
                .shown_permissions(&entry.id, settings);
            let setting = PostureSetting {
                key: descriptor.name,
                label: descriptor.label,
                choices: AcpPermissions::ALL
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
                    .collect(),
                current: AcpPermissions::ALL
                    .iter()
                    .position(|permissions| *permissions == shown),
                modified: shown != AcpPermissions::default(),
            };
            let provider = entry.id.clone();
            let reset_provider = entry.id.clone();
            section = section.child(posture_setting(
                &setting,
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
            for descriptor in provider_management::approval_posture_settings(&entry.id) {
                let SettingValues::Fixed(fixed) = descriptor.values else {
                    continue;
                };
                let setting = PostureSetting {
                    key: descriptor.key,
                    label: descriptor.label,
                    choices: fixed
                        .iter()
                        .map(|choice| PostureChoice {
                            words: choice_words(choice),
                            meaning: choice
                                .plain
                                .map(|plain| plain.meaning.to_owned())
                                .unwrap_or_default(),
                            spelling: choice.value,
                        })
                        .collect(),
                    current: window.settings.displayed_choice_index(descriptor, settings),
                    modified: window
                        .settings
                        .row_differs_from_default(descriptor, settings),
                };
                section = section.child(posture_setting(
                    &setting,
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

/// Every other Setting configuring a Native Provider: Codex's "Reasoning summary".
fn other_settings(entry: &ProviderInventoryEntry) -> Vec<&'static SettingDescriptor> {
    if entry.kind != ProviderKind::Native {
        return Vec::new();
    }
    provider_management::other_provider_settings(&entry.id)
        .into_iter()
        .filter(|descriptor| matches!(descriptor.values, SettingValues::Fixed(choices) if !choices.is_empty()))
        .collect()
}

/// A Provider Setting's head: the dot where it has left its default, its label, and then "Reset".
fn setting_head(
    key: &str,
    label: El,
    modified: bool,
    kit: &Kit,
    reset: impl Fn(&mut Window) + 'static,
) -> El {
    let mut head = row().w_full().gap(6.0).center_y();
    if modified {
        head = head.child(el().size(6.0, 6.0).radius(3.0).fill(kit.c.bg_accent));
    }
    head = head.child(label);
    if modified {
        head = head.child(el().grow(1.0)).child(
            Button::new("Reset")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(reset)
                .build(kit)
                .key(setting_reset_key(key)),
        );
    }
    head
}

/// One Approval Posture Setting: its label, "Reset" where it has left its default, and a row per choice of the
/// choice's plain words, what it means and its Config Document spelling. The choices are one Tab stop: the arrows
/// move among them choosing as they go, as a radio group's do, and `Space` chooses the one in focus. Below the two-column floor each choice takes two lines,
/// the meaning wrapped beneath; beside it the meaning wraps onto a second line where it must.
fn posture_setting(
    setting: &PostureSetting,
    narrow: bool,
    kit: &Kit,
    choose: impl Fn(&mut Window, usize) + Clone + 'static,
    reset: impl Fn(&mut Window) + 'static,
) -> El {
    let c = &kit.c;
    let head = setting_head(
        setting.key,
        text(setting.label).font(kit.ty.small).color(c.text_faint),
        setting.modified,
        kit,
        reset,
    )
    .px(8.0)
    .pt(4.0);
    let mut group = col()
        .role("radiogroup")
        .label(setting.label)
        .focus_group()
        .w_full()
        .gap(2.0)
        .child(head);
    let count = setting.choices.len();
    for (index, choice) in setting.choices.iter().enumerate() {
        let on = setting.current == Some(index);
        let mark = row().w(16.0).justify_center().child(if on {
            icon(kit.glyph.check_small, 12.0).color(c.icon_base)
        } else {
            el()
        });
        let spelling = text(choice.spelling)
            .key(setting_spelling_key(setting.key, index))
            .font(kit.ty.mono)
            .color(c.text_faint);
        let meaning = text(choice.meaning.clone())
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap();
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
                .child(meaning.pl(24.0))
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
                .child(meaning.max_lines(2).grow(1.0).shrink().min_w(0.0))
                .child(spelling)
        };
        let press = choose.clone();
        let key = choose.clone();
        let item = base
            .key(setting_choice_key(setting.key, index))
            .role("radio")
            .label(choice.words.clone())
            .description(choice.meaning.clone())
            .checked(on)
            .position_in_set(index + 1, count)
            .focusable(true)
            .focus_selected(on)
            .w_full()
            .px(8.0)
            .radius(kit.radius.sm)
            .cursor(Cursor::Pointer)
            .on_press(move |window: &mut Window| press(window, index))
            .on_key(move |window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                if !is_space(ev) {
                    return false;
                }
                if !tx.key_repeat() {
                    key(window, index);
                }
                true
            });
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
    let settings = window.model.settings();
    let current = window.settings.displayed_choice_index(descriptor, settings);
    let modified = window
        .settings
        .row_differs_from_default(descriptor, settings);
    let head = setting_head(
        descriptor.key,
        text(descriptor.label)
            .font(kit.ty.small_medium)
            .color(c.text_muted),
        modified,
        kit,
        move |window: &mut Window| window.reset_descriptor(descriptor),
    );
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
                .key(setting_choice_key(descriptor.key, index)),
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
            Button::new(provider_management::EDIT_DEFINITION)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.open_manual_form(Some(provider.clone()), tx);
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

/// The footer on the Providers tab: the note of what is changed in the TUI, or what the last check said, beside the
/// checks it offers.
pub(crate) fn footer(window: &Window, kit: &Kit, note: &'static str) -> El {
    let c = &kit.c;
    let view = &window.settings.providers;
    let lead = match &view.foot_notice {
        Some(FootNotice::Failure(failure)) => text(failure.clone())
            .role("status")
            .live_region(LiveRegion::Polite)
            .color(c.danger.fg),
        Some(FootNotice::Note(said)) => text(said.clone())
            .role("status")
            .live_region(LiveRegion::Polite)
            .color(c.text_muted),
        None => text(note).color(c.text_muted),
    };
    row()
        .key(super::SETTINGS_FOOT_KEY)
        .w_full()
        .h(FOOTER_HEIGHT)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            lead.key(SETTINGS_FOOT_NOTE_KEY)
                .font(kit.ty.small)
                .wrap()
                .max_lines(2)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            Button::new(if view.checking_updates.is_some() {
                CHECKING_FOR_UPDATES
            } else {
                CHECK_FOR_UPDATES
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(view.checking_updates.is_some())
            .on_press_tx(runs(SemanticCommandId::SettingsProvidersCheckUpdates))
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
            .on_press_tx(runs(SemanticCommandId::SettingsProvidersRecheck))
            .build(kit)
            .key(RECHECK_ALL_KEY),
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
                .on_press_tx(runs(SemanticCommandId::SettingsProviderLeave))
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
