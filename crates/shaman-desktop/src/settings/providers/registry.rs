//! The ACP Registry browser (spec #919, Slice G): the Providers tab's subview listing what the ACP Registry offers,
//! from which a reader installs, or updates, an ACP Provider without leaving the settings sheet.
//!
//! It reads the Server's `GET /v1/providers/registry` as it opens, and afresh (`?refresh=true`) where the reader asks.
//! The left pane searches it live by name, ID and description and lists it as `shaman-client-model`'s
//! [`provider_management::browse`] orders it, what runs on this machine first and what does not dimmed at the foot, each
//! row badged `Update`, `Installed` or `Quarantined`, or spinning while it installs. The right pane is the selected
//! entry's: its channel, chosen among those it offers, the cue that its download goes unchecked where the ACP Registry
//! publishes no checksum for it, why it is quarantined, and what installs it. Installing a quarantined entry asks first,
//! the question standing where the install button stood until it is answered.
//!
//! An install is the reader's to start and the Server's to finish: several may run at once, each spinning on its own
//! row, and the reader may step back to the Providers while they do. Where the ACP Registry cannot be reached, the
//! browser offers what the Server read of it last under a banner saying how old that is, with "Refresh".

use std::collections::{HashMap, HashSet};

use rune::{Cursor, El, KeyEvent, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, Spinner, TextInput};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::provider_management::{self, RegistryBadge};
use shaman_protocol::{
    AcpChannel, ProviderId, RegistryCatalog, RegistryCatalogEntry, RegistryInstall, RegistryUpdate,
};

use super::{FOOTER_HEIGHT, Geometry, SUBVIEW_KEY, providers_ask, runs};
use crate::chords::{ListStep, list_step};
use crate::icons;
use crate::run::Ask;
use crate::run::own::{ProviderFailure, ProvidersRequest};
use crate::window::Window;

#[cfg(test)]
mod tests;

/// The width of the browser's list beside its details.
const LIST_WIDTH: f32 = 292.0;

/// The height of the list where it stacks over the details, its search included.
const STACKED_LIST_HEIGHT: f32 = 260.0;

/// The height of the search bar over the list, and of the offline banner over both panes.
const SEARCH_HEIGHT: f32 = 48.0;
const BANNER_HEIGHT: f32 = 36.0;

/// Element keys of the ACP Registry browser.
pub(crate) const REGISTRY_KEY: &str = "settings-registry";
pub(crate) const SEARCH_KEY: &str = "settings-registry-search";
pub(crate) const REFRESH_KEY: &str = "settings-registry-refresh";
pub(crate) const OFFLINE_KEY: &str = "settings-registry-offline";
pub(crate) const OFFLINE_REFRESH_KEY: &str = "settings-registry-offline-refresh";
pub(crate) const LIST_KEY: &str = "settings-registry-list";
pub(crate) const ROWS_KEY: &str = "settings-registry-rows";
pub(crate) const STATUS_KEY: &str = "settings-registry-status";
pub(crate) const RETRY_KEY: &str = "settings-registry-retry";
pub(crate) const DETAIL_KEY: &str = "settings-registry-detail";
pub(crate) const TITLE_KEY: &str = "settings-registry-title";
pub(crate) const CHANNELS_KEY: &str = "settings-registry-channels";
pub(crate) const UNVERIFIED_KEY: &str = "settings-registry-unverified";
pub(crate) const QUARANTINE_KEY: &str = "settings-registry-quarantine";
pub(crate) const UNSUPPORTED_KEY: &str = "settings-registry-unsupported";
pub(crate) const INSTALL_KEY: &str = "settings-registry-install";
pub(crate) const INSTALLING_KEY: &str = "settings-registry-installing";
pub(crate) const CONFIRM_KEY: &str = "settings-registry-confirm";
pub(crate) const CONFIRM_INSTALL_KEY: &str = "settings-registry-confirm-install";
pub(crate) const CONFIRM_CANCEL_KEY: &str = "settings-registry-confirm-cancel";
pub(crate) const OUTCOME_KEY: &str = "settings-registry-outcome";
pub(crate) const SHOW_INSTALLED_KEY: &str = "settings-registry-show-installed";

/// Element key of an entry's row.
pub(crate) fn row_key(provider: &ProviderId) -> String {
    format!("settings-registry-row-{provider}")
}

/// Element key of what an entry's row is badged with, or the spinner it shows while it installs.
pub(crate) fn badges_key(provider: &ProviderId) -> String {
    format!("settings-registry-badges-{provider}")
}

/// Element key of the button choosing `channel` for the selected entry.
pub(crate) fn channel_key(channel: AcpChannel) -> String {
    format!("settings-registry-channel-{channel}")
}

/// What a row and the details call an entry the ACP Registry has quarantined.
pub(crate) const QUARANTINED: &str = "Quarantined";

/// What the details say of a download the ACP Registry publishes no checksum for.
pub(crate) const UNVERIFIED_CHECKSUM: &str = "Unverified checksum";
pub(crate) const UNVERIFIED_EXPLAINED: &str = "The ACP registry publishes no checksum for this build, so Shaman can't \
     check the download. You can still install it.";

/// What asks before a quarantined entry is installed.
pub(crate) const CONFIRM_TITLE: &str = "Install it anyway?";
pub(crate) const CONFIRM_WORDS: &str =
    "Install it only if you trust this release despite why the ACP registry quarantined it.";

/// How an install or an update the reader started from the browser ended.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Outcome {
    Done(String),
    Failed(ProviderFailure),
}

/// What the window holds of the ACP Registry browser. It outlives the subview, so an install started in it still
/// spins there as the reader comes back, and is forgotten as the sheet shuts.
#[derive(Clone, Debug, Default)]
pub(crate) struct RegistryBrowser {
    catalog: Option<RegistryCatalog>,
    /// The read in flight, while one is, and whether it reads the ACP Registry afresh.
    reading: Option<(u64, bool)>,
    read_failure: Option<String>,
    pub(crate) search: TextEdit,
    selected: Option<ProviderId>,
    /// The channel the reader chose for an entry, where they chose one over its default.
    channels: HashMap<ProviderId, AcpChannel>,
    /// The quarantined entry whose install waits on the reader's word.
    armed: Option<ProviderId>,
    /// Installs and updates in flight, each by the entry it is of.
    installing: HashMap<ProviderId, u64>,
    /// Which of those in flight are updates.
    updating: HashSet<ProviderId>,
    outcomes: HashMap<ProviderId, Outcome>,
}

impl RegistryBrowser {
    /// The entries listed for the search typed, in listing order.
    fn listed(&self) -> Vec<&RegistryCatalogEntry> {
        self.catalog
            .as_ref()
            .map(|catalog| provider_management::browse(catalog, &self.search.text))
            .unwrap_or_default()
    }

    /// The entry the details show: the one chosen where it is still listed, else the first listed.
    pub(crate) fn selected_entry(&self) -> Option<&RegistryCatalogEntry> {
        let listed = self.listed();
        self.selected
            .as_ref()
            .and_then(|selected| listed.iter().copied().find(|entry| entry.id == *selected))
            .or_else(|| listed.first().copied())
    }

    /// The channel the reader chose for `entry`, where it is one it offers.
    fn chosen_channel(&self, entry: &RegistryCatalogEntry) -> Option<AcpChannel> {
        self.channels
            .get(&entry.id)
            .copied()
            .filter(|channel| entry.available_channels.contains(channel))
    }

    /// Whether an install of `provider` is in flight.
    pub(crate) fn is_installing(&self, provider: &ProviderId) -> bool {
        self.installing.contains_key(provider)
    }

    /// Forgets what the reader chose and what is in flight, as the sheet shuts; the catalog last read stays to show
    /// while the next read runs.
    pub(crate) fn clear_transient(&mut self) {
        let catalog = self.catalog.take();
        *self = Self {
            catalog,
            ..Self::default()
        };
    }

    /// Takes `catalog` as read, for a scene or a test.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose(&mut self, catalog: RegistryCatalog, selected: Option<&str>) {
        self.catalog = Some(catalog);
        self.selected = selected.map(ProviderId::new);
    }

    /// Has `provider` spin as installing, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_installing(&mut self, provider: &str) {
        self.installing.insert(ProviderId::new(provider), 0);
    }

    /// Arms the confirmation installing quarantined `provider`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_armed(&mut self, provider: &str) {
        self.armed = Some(ProviderId::new(provider));
    }

    /// Chooses `channel` for `provider`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_channel(&mut self, provider: &str, channel: AcpChannel) {
        self.channels.insert(ProviderId::new(provider), channel);
    }

    /// Searches for `query`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_search(&mut self, query: &str) {
        self.search = TextEdit::new(query);
    }
}

/// What an install leaves noted on its entry.
fn installed_words(install: &RegistryInstall) -> String {
    let done = format!("Installed v{} via {}.", install.version, install.channel);
    if provider_management::checksum_unverified(install) {
        format!("{done} Its checksum wasn't published, so the download wasn't checked.")
    } else {
        done
    }
}

impl super::ProvidersView {
    /// The channel an install or update of `entry` goes through: the one the reader chose, else the one it is
    /// installed from, which an update keeps to, else its default.
    pub(crate) fn registry_channel(&self, entry: &RegistryCatalogEntry) -> Option<AcpChannel> {
        let installed = self
            .inventory
            .as_ref()
            .and_then(|inventory| inventory.entry(&entry.id))
            .and_then(|provider| provider.registry.as_ref())
            .map(|install| install.channel)
            .filter(|_| entry.installed_version.is_some());
        self.registry
            .chosen_channel(entry)
            .or(installed)
            .or(entry.default_channel)
            .or_else(|| entry.available_channels.first().copied())
    }
}

impl Window {
    /// Opens the ACP Registry browser, reading what the ACP Registry offers where nothing is read or being read.
    pub(crate) fn open_registry_browser(&mut self, tx: &mut Tx) {
        self.open_providers_subview(super::ProvidersSubview::Registry, tx);
        if self.settings.providers.registry.reading.is_none() {
            self.read_registry(false);
        }
    }

    /// Asks for what the ACP Registry offers, afresh where `refresh` asks, unless a read is in flight already.
    fn read_registry(&mut self, refresh: bool) {
        if self.settings.providers.registry.reading.is_some() {
            return;
        }
        let request_id = self.settings.providers.take_request_id();
        self.settings.providers.registry.reading = Some((request_id, refresh));
        self.reply(vec![providers_ask(ProvidersRequest::ReadRegistry {
            request_id,
            refresh,
        })]);
    }

    /// Reads the ACP Registry afresh.
    pub(crate) fn refresh_registry(&mut self) {
        self.read_registry(true);
    }

    /// Answers the browser's semantic commands while it is open, answering whether `command` was one of them.
    pub(crate) fn run_registry_command(&mut self, command: SemanticCommandId) -> bool {
        match command {
            SemanticCommandId::RegistryBrowserRefresh => {
                self.refresh_registry();
                true
            }
            SemanticCommandId::RegistryBrowserInstall => {
                self.install_selected_entry();
                true
            }
            SemanticCommandId::RegistryBrowserChannelCycle => {
                self.cycle_selected_channel();
                true
            }
            _ => false,
        }
    }

    /// Chooses `provider` for the details, disarming a confirmation armed on another.
    fn select_registry_entry(&mut self, provider: ProviderId, tx: &mut Tx, show_ring: bool) {
        let browser = &mut self.settings.providers.registry;
        if browser.armed.as_ref() != Some(&provider) {
            browser.armed = None;
        }
        let key = row_key(&provider);
        browser.selected = Some(provider);
        tx.focus(key.clone(), show_ring);
        tx.scroll_into_view_in(LIST_KEY, key);
    }

    /// Steps the list's selection by `step`, stopping at either end.
    fn step_registry_entry(&mut self, step: ListStep, tx: &mut Tx) {
        let browser = &self.settings.providers.registry;
        let ids = browser
            .listed()
            .into_iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>();
        if ids.is_empty() {
            return;
        }
        let current = browser
            .selected_entry()
            .and_then(|entry| ids.iter().position(|id| *id == entry.id))
            .unwrap_or(0);
        let next = match step {
            ListStep::Previous => current.saturating_sub(1),
            ListStep::Next => (current + 1).min(ids.len() - 1),
        };
        self.select_registry_entry(ids[next].clone(), tx, true);
    }

    /// Chooses `channel` for the selected entry's install.
    fn choose_registry_channel(&mut self, provider: ProviderId, channel: AcpChannel) {
        self.settings
            .providers
            .registry
            .channels
            .insert(provider, channel);
    }

    /// Steps the selected entry's channel to the next it offers, wrapping past the last.
    fn cycle_selected_channel(&mut self) {
        let view = &self.settings.providers;
        let Some(entry) = view.registry.selected_entry() else {
            return;
        };
        let Some(next) = provider_management::next_channel(entry, view.registry_channel(entry))
        else {
            return;
        };
        let provider = entry.id.clone();
        self.choose_registry_channel(provider, next);
    }

    /// What pressing the selected entry's primary action does: installs it, or updates it where an update is offered,
    /// first arming the confirmation where the ACP Registry has quarantined it.
    fn install_selected_entry(&mut self) {
        let browser = &self.settings.providers.registry;
        let Some(entry) = browser.selected_entry() else {
            return;
        };
        if !entry.platform_supported
            || browser.is_installing(&entry.id)
            || RegistryBadge::of(entry) == Some(RegistryBadge::Installed)
        {
            return;
        }
        let provider = entry.id.clone();
        if entry.quarantine_reason.is_some() {
            self.settings.providers.registry.armed = Some(provider);
            return;
        }
        self.install_registry_entry(provider);
    }

    /// Installs `provider`, or updates it where it is installed already, through the channel chosen for it.
    pub(crate) fn install_registry_entry(&mut self, provider: ProviderId) {
        let browser = &self.settings.providers.registry;
        let Some(entry) = browser
            .catalog
            .as_ref()
            .and_then(|catalog| catalog.entries.iter().find(|entry| entry.id == provider))
        else {
            return;
        };
        if browser.is_installing(&provider) {
            return;
        }
        let update = entry.installed_version.is_some();
        let channel = if update {
            // An update keeps to the channel installed from unless the reader chose another.
            browser.chosen_channel(entry)
        } else {
            self.settings.providers.registry_channel(entry)
        };
        let request_id = self.settings.providers.take_request_id();
        let browser = &mut self.settings.providers.registry;
        browser.armed = None;
        browser.outcomes.remove(&provider);
        browser.installing.insert(provider.clone(), request_id);
        let request = if update {
            browser.updating.insert(provider.clone());
            ProvidersRequest::Update {
                request_id,
                provider,
                channel,
            }
        } else {
            browser.updating.remove(&provider);
            ProvidersRequest::Install {
                request_id,
                provider,
                channel,
            }
        };
        self.reply(vec![providers_ask(request)]);
    }

    /// Takes the answer to a read of the ACP Registry, answering whether it was the one in flight.
    pub(crate) fn take_registry_read(
        &mut self,
        request_id: u64,
        result: Result<RegistryCatalog, ProviderFailure>,
    ) -> bool {
        let browser = &mut self.settings.providers.registry;
        if browser.reading.map(|(id, _)| id) != Some(request_id) {
            return false;
        }
        browser.reading = None;
        match result {
            Ok(catalog) => {
                browser.catalog = Some(catalog);
                browser.read_failure = None;
            }
            Err(failure) => browser.read_failure = Some(failure.message),
        }
        true
    }

    /// Takes the answer to an install the browser started, answering the asks it owes: the ACP Registry and the
    /// Providers read again, so the entry wears its badge and the Provider is listed.
    pub(crate) fn take_registry_install(
        &mut self,
        tx: &mut Tx,
        request_id: u64,
        provider: ProviderId,
        result: Result<String, ProviderFailure>,
    ) -> Option<Vec<Ask>> {
        let browser = &mut self.settings.providers.registry;
        if browser.installing.get(&provider) != Some(&request_id) {
            return None;
        }
        browser.installing.remove(&provider);
        browser.updating.remove(&provider);
        let outcome = match result {
            Ok(note) => {
                tx.announce(note.clone(), LiveRegion::Polite);
                Outcome::Done(note)
            }
            Err(failure) => Outcome::Failed(failure),
        };
        browser.outcomes.insert(provider, outcome);
        let mut asks = Vec::new();
        if browser.reading.is_none() {
            let request_id = self.settings.providers.take_request_id();
            self.settings.providers.registry.reading = Some((request_id, false));
            asks.push(providers_ask(ProvidersRequest::ReadRegistry {
                request_id,
                refresh: false,
            }));
        }
        asks.extend(self.settings.providers.begin_read());
        Some(asks)
    }

    /// Whether `request_id` is an update the browser started.
    pub(crate) fn registry_update_in_flight(&self, request_id: u64, provider: &ProviderId) -> bool {
        let browser = &self.settings.providers.registry;
        browser.updating.contains(provider) && browser.installing.get(provider) == Some(&request_id)
    }

    /// Steps back to the Providers with `provider` chosen there.
    fn show_installed(&mut self, provider: ProviderId, tx: &mut Tx) {
        self.settings.providers.selected = Some(provider);
        self.leave_providers_subview(tx);
    }
}

/// What an install's answer notes, for the window's own answers.
pub(crate) fn install_note(
    result: Result<RegistryInstall, ProviderFailure>,
) -> Result<String, ProviderFailure> {
    result.map(|install| installed_words(&install))
}

/// What an update the browser started notes.
pub(crate) fn update_note(
    result: Result<RegistryUpdate, ProviderFailure>,
) -> Result<String, ProviderFailure> {
    result.map(|update| provider_management::update_words(&update))
}

/// The list's keys: `↑`/`↓` (`⌃P`/`⌃N` on a Mac) move the selection.
fn list_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.step_registry_entry(step, tx);
        return true;
    }
    false
}

/// The browser: the offline banner where the ACP Registry could not be reached, over the list and the details.
pub(crate) fn body(window: &Window, kit: &Kit, geometry: Geometry) -> El {
    let c = &kit.c;
    let browser = &window.settings.providers.registry;
    let total = geometry.body_height + FOOTER_HEIGHT;
    let banner = offline_banner(browser, kit);
    let split_height = (total - if banner.is_some() { BANNER_HEIGHT } else { 0.0 }).max(0.0);
    let list_height = if geometry.narrow {
        STACKED_LIST_HEIGHT.min(split_height * 0.45)
    } else {
        split_height
    };
    let detail_height = if geometry.narrow {
        (split_height - list_height).max(0.0)
    } else {
        split_height
    };

    let mut list_pane = col()
        .fill(c.layer_01)
        .min_w(0.0)
        .h(list_height)
        .child(search_bar(window, kit))
        .child(
            col()
                .key(LIST_KEY)
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                // A grown viewport's own bound: a `max_h` alone collapses it to 0 pt in Rune.
                .h((list_height - SEARCH_HEIGHT).max(0.0))
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(list_rows(window, kit)),
        );
    list_pane = if geometry.narrow {
        list_pane
            .w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
    } else {
        list_pane
            .w(LIST_WIDTH)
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
        .child(detail_content(window, kit));
    let split = if geometry.narrow {
        col().w_full()
    } else {
        row().w_full()
    }
    .h(split_height)
    .min_h(0.0)
    .child(list_pane)
    .child(detail);
    col().key(SUBVIEW_KEY).w_full().h(total).min_h(0.0).child(
        col()
            .key(REGISTRY_KEY)
            .w_full()
            .h(total)
            .min_h(0.0)
            .children(banner)
            .child(split),
    )
}

/// The banner saying the ACP Registry could not be reached and how old what is shown is, with "Refresh".
fn offline_banner(browser: &RegistryBrowser, kit: &Kit) -> Option<El> {
    let catalog = browser.catalog.as_ref().filter(|catalog| catalog.stale)?;
    let c = &kit.c;
    let ago = provider_management::read_ago(catalog.fetched_at_millis, now_millis());
    let refreshing = browser.reading.is_some_and(|(_, refresh)| refresh);
    Some(
        row()
            .key(OFFLINE_KEY)
            .role("status")
            .w_full()
            .h(BANNER_HEIGHT)
            .px(14.0)
            .gap(8.0)
            .center_y()
            .fill(c.warning.bg)
            .border_sides([0.0, 0.0, 1.0, 0.0], c.warning.border)
            .child(
                text(format!("Offline — showing the ACP registry as read {ago}."))
                    .font(kit.ty.small)
                    .color(c.warning.fg)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                Button::new(if refreshing {
                    "Refreshing…"
                } else {
                    "Refresh"
                })
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Mini)
                .disabled(refreshing)
                .on_press_tx(runs(SemanticCommandId::RegistryBrowserRefresh))
                .build(kit)
                .key(OFFLINE_REFRESH_KEY),
            ),
    )
}

/// The time now, in milliseconds since the Unix epoch, which how old what was read is told against.
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The live search over the list, its clear button only while there is something to clear, beside "Refresh".
fn search_bar(window: &Window, kit: &Kit) -> El {
    let browser = &window.settings.providers.registry;
    let mut search = TextInput::new(&browser.search)
        .label("Search the ACP registry")
        .placeholder("Search the ACP registry")
        .leading_icon(kit.glyph.search)
        .width(None)
        .on_edit(|window: &mut Window| &mut window.settings.providers.registry.search)
        .on_change(|window: &mut Window, _| {
            window.settings.providers.registry.armed = None;
        });
    if !browser.search.text.is_empty() {
        search = search.clear_button().on_action(|window: &mut Window, _| {
            window.settings.providers.registry.search = TextEdit::new("");
        });
    }
    let refreshing = browser.reading.is_some_and(|(_, refresh)| refresh);
    let bar = row()
        .w_full()
        .h(SEARCH_HEIGHT)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .child(search.build(kit).key(SEARCH_KEY).grow(1.0).min_w(0.0));
    // Offline, the banner over both panes offers "Refresh" in its place.
    if browser
        .catalog
        .as_ref()
        .is_some_and(|catalog| catalog.stale)
    {
        return bar;
    }
    bar.child(
        Button::new(if refreshing {
            "Refreshing…"
        } else {
            "Refresh"
        })
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .disabled(refreshing)
        .on_press_tx(runs(SemanticCommandId::RegistryBrowserRefresh))
        .build(kit)
        .key(REFRESH_KEY),
    )
}

/// The list's rows, or what stands in for them before the ACP Registry is read.
fn list_rows(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let browser = &window.settings.providers.registry;
    let mut rows = col()
        .key(ROWS_KEY)
        .role("listbox")
        .label("ACP registry")
        .focus_group()
        .w_full()
        .px(8.0)
        .pb(8.0)
        .gap(2.0)
        .on_key(list_key);
    if browser.catalog.is_none() {
        let status = match &browser.read_failure {
            Some(failure) => col()
                .key(STATUS_KEY)
                .w_full()
                .px(8.0)
                .py(8.0)
                .gap(8.0)
                .child(
                    text(format!("Couldn't read the ACP registry. {failure}"))
                        .role("status")
                        .live_region(LiveRegion::Polite)
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                )
                .child(
                    Button::new("Try again")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press_tx(runs(SemanticCommandId::RegistryBrowserRefresh))
                        .build(kit)
                        .key(RETRY_KEY),
                ),
            None => row()
                .key(STATUS_KEY)
                .px(8.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .child(Spinner::new().size(12.0).color(c.text_muted).build(kit))
                .child(
                    text("Reading the ACP registry…")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        };
        return rows.child(status);
    }
    if let Some(failure) = &browser.read_failure {
        rows = rows.child(
            text(format!("Couldn't refresh the ACP registry. {failure}"))
                .key(STATUS_KEY)
                .role("status")
                .live_region(LiveRegion::Polite)
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap()
                .px(8.0)
                .pb(4.0),
        );
    }
    let listed = browser.listed();
    if listed.is_empty() {
        return rows.child(
            text("Nothing in the ACP registry matches.")
                .key(STATUS_KEY)
                .font(kit.ty.small)
                .color(c.text_muted)
                .px(8.0)
                .py(8.0),
        );
    }
    let selected = browser.selected_entry().map(|entry| entry.id.clone());
    let total = listed.len();
    for (index, entry) in listed.into_iter().enumerate() {
        rows = rows.child(list_row(
            browser,
            entry,
            selected.as_ref() == Some(&entry.id),
            (index + 1, total),
            kit,
        ));
    }
    rows
}

/// A warning pill, for what a [`Badge`] has no variant of.
fn warning_pill(words: &str, kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .px(5.0)
        .h(16.0)
        .center()
        .radius(3.0)
        .fill(c.warning.bg)
        .border(0.5, c.warning.border)
        .child(
            text(words.to_owned())
                .font(kit.ty.small_medium)
                .color(c.warning.fg),
        )
}

/// One entry's row: the ACP Provider glyph, its name, ID and version, and its badges or the spinner of its install.
fn list_row(
    browser: &RegistryBrowser,
    entry: &RegistryCatalogEntry,
    selected: bool,
    (position, total): (usize, usize),
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut badges = row().key(badges_key(&entry.id)).gap(4.0).center_y();
    let mut described = Vec::new();
    if browser.is_installing(&entry.id) {
        badges = badges.child(
            Spinner::new()
                .size(12.0)
                .color(c.text_accent)
                .build(kit)
                .label("Installing"),
        );
        described.push("installing");
    } else if !entry.platform_supported {
        badges = badges.child(text("Unsupported").font(kit.ty.small).color(c.text_faint));
        described.push("unsupported");
    } else {
        if entry.quarantine_reason.is_some() {
            badges = badges.child(warning_pill(QUARANTINED, kit));
            described.push("quarantined");
        }
        match RegistryBadge::of(entry) {
            Some(RegistryBadge::UpdateAvailable) => {
                badges = badges.child(
                    Badge::new("Update")
                        .variant(BadgeVariant::Accent)
                        .build(kit),
                );
                described.push("update available");
            }
            Some(RegistryBadge::Installed) => {
                badges = badges.child(
                    Badge::new("Installed")
                        .variant(BadgeVariant::Subtle)
                        .build(kit),
                );
                described.push("installed");
            }
            None => {}
        }
    }
    let supported = entry.platform_supported;
    let id = entry.id.clone();
    let mut item = row()
        .key(row_key(&entry.id))
        .role("option")
        .label(entry.name.clone())
        .description(described.join(", "))
        .position_in_set(position, total)
        .focusable(true)
        .focus_selected(selected)
        .w_full()
        .px(8.0)
        .py(7.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.md)
        .cursor(Cursor::Pointer)
        .on_focus_change({
            let id = id.clone();
            move |window: &mut Window, focused: bool, _| {
                let browser = &mut window.settings.providers.registry;
                if focused && browser.selected.as_ref() != Some(&id) {
                    browser.selected = Some(id.clone());
                    browser.armed = None;
                }
            }
        })
        .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
            window.select_registry_entry(id.clone(), tx, false);
        })
        .child(icons::glyph(
            shaman_icons::ACP_PROVIDER,
            13.0,
            if supported { c.icon_base } else { c.icon_faint },
        ))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(entry.name.clone())
                        .font(if selected {
                            kit.ty.ui_medium
                        } else {
                            kit.ty.ui
                        })
                        .color(if supported { c.text_base } else { c.text_faint })
                        .truncate(),
                )
                .child(
                    text(format!("{} · v{}", entry.id, entry.version))
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .truncate(),
                ),
        )
        .child(badges);
    if !supported {
        item = item.opacity(0.65);
    }
    if selected {
        item.fill(c.layer_03)
    } else {
        kit.interactive(item)
    }
}

/// A box a note stands in, in the tone of its colours.
fn note_box(fill: rune::Color, border: rune::Color, kit: &Kit) -> El {
    col()
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(4.0)
        .radius(kit.radius.md)
        .fill(fill)
        .border(1.0, border)
}

/// The selected entry's details.
fn detail_content(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let browser = &window.settings.providers.registry;
    let Some(entry) = browser.selected_entry() else {
        return col().w_full().py(40.0).center().child(
            text(if browser.catalog.is_some() {
                "No entry chosen"
            } else {
                "Reading the ACP registry…"
            })
            .font(kit.ty.ui)
            .color(c.text_muted),
        );
    };
    let mut content = col().w_full().px(20.0).py(16.0).gap(12.0).min_w(0.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .min_w(0.0)
            .child(icons::glyph(shaman_icons::ACP_PROVIDER, 16.0, c.icon_base))
            .child(
                text(entry.name.clone())
                    .key(TITLE_KEY)
                    .role("heading")
                    .level(3)
                    .font(kit.ty.body_medium)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
            .child(
                text(format!("v{}", entry.version))
                    .font(kit.ty.mono)
                    .color(c.text_faint),
            )
            .child(el().grow(1.0))
            .child(
                text(entry.id.to_string())
                    .font(kit.ty.mono)
                    .color(c.text_faint)
                    .truncate()
                    .min_w(0.0),
            ),
    );
    if !entry.description.is_empty() {
        content = content.child(
            text(entry.description.clone())
                .font(kit.ty.ui)
                .color(c.text_muted)
                .wrap(),
        );
    }
    if let Some(installed) = &entry.installed_version {
        let words = if *installed == entry.version {
            format!("v{installed} is installed.")
        } else {
            format!(
                "v{installed} is installed; the ACP registry offers v{}.",
                entry.version
            )
        };
        content = content.child(text(words).font(kit.ty.small).color(c.text_muted).wrap());
    }
    if !entry.platform_supported {
        content = content.child(
            note_box(c.layer_02, c.border_base, kit)
                .key(UNSUPPORTED_KEY)
                .child(
                    text(provider_management::UNSUPPORTED_PLATFORM)
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                )
                .child(
                    text("The ACP registry offers no build of it that runs on this machine.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );
    }
    if let Some(reason) = &entry.quarantine_reason {
        content = content.child(
            note_box(c.warning.bg, c.warning.border, kit)
                .key(QUARANTINE_KEY)
                .role("group")
                .label("Quarantined in the ACP registry")
                .child(
                    text("Quarantined in the ACP registry")
                        .font(kit.ty.ui_medium)
                        .color(c.warning.fg),
                )
                .child(
                    text(reason.clone())
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                ),
        );
    }
    let view = &window.settings.providers;
    if entry.platform_supported {
        content = content.child(channel_row(view, entry, kit));
        if unverified(view, entry) {
            content = content.child(
                text(UNVERIFIED_EXPLAINED)
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .wrap(),
            );
        }
    }
    match browser.outcomes.get(&entry.id) {
        Some(Outcome::Done(note)) => {
            let provider = entry.id.clone();
            content = content.child(
                note_box(c.info.bg, c.info.border, kit)
                    .key(OUTCOME_KEY)
                    .child(
                        row()
                            .w_full()
                            .gap(10.0)
                            .center_y()
                            .child(
                                text(note.clone())
                                    .font(kit.ty.small)
                                    .color(c.info.fg)
                                    .wrap()
                                    .grow(1.0)
                                    .min_w(0.0),
                            )
                            .child(
                                Button::new("Show in providers")
                                    .variant(ButtonVariant::Outline)
                                    .control_size(ControlSize::Mini)
                                    .on_press_tx(move |window: &mut Window, tx: &mut Tx| {
                                        window.show_installed(provider.clone(), tx);
                                    })
                                    .build(kit)
                                    .key(SHOW_INSTALLED_KEY),
                            ),
                    ),
            );
        }
        Some(Outcome::Failed(failure)) => {
            let verb = if entry.installed_version.is_some() {
                "update"
            } else {
                "install"
            };
            content = content.child(
                note_box(c.danger.bg, c.danger.border, kit)
                    .key(OUTCOME_KEY)
                    .child(
                        text(format!("Couldn't {verb} it. {}", failure.message))
                            .role("status")
                            .live_region(LiveRegion::Polite)
                            .font(kit.ty.small)
                            .color(c.danger.fg)
                            .wrap(),
                    ),
            );
        }
        None => {}
    }
    if let Some(action) = primary_action(view, entry, kit) {
        content = content.child(action);
    }
    content
}

/// Whether installing `entry` through the channel chosen downloads what the ACP Registry publishes no checksum for.
fn unverified(view: &super::ProvidersView, entry: &RegistryCatalogEntry) -> bool {
    view.registry_channel(entry) == Some(AcpChannel::Binary)
        && entry.checksum_published == Some(false)
}

/// The channel an install goes through: a button for each where the entry offers more than one, beside the cue that
/// the download goes unchecked.
fn channel_row(view: &super::ProvidersView, entry: &RegistryCatalogEntry, kit: &Kit) -> El {
    let c = &kit.c;
    let chosen = view.registry_channel(entry);
    let mut channels = row().key(CHANNELS_KEY).w_full().gap(10.0).center_y().child(
        text("Install channel")
            .font(kit.ty.small_medium)
            .color(c.text_muted),
    );
    if entry.available_channels.len() > 1 {
        let mut buttons = row()
            .role("radiogroup")
            .label("Install channel")
            .gap(4.0)
            .center_y();
        for &channel in &entry.available_channels {
            let on = chosen == Some(channel);
            let provider = entry.id.clone();
            buttons = buttons.child(
                Button::new(channel.as_str())
                    .variant(if on {
                        ButtonVariant::Contrast
                    } else {
                        ButtonVariant::Outline
                    })
                    .control_size(ControlSize::Small)
                    .on_press(move |window: &mut Window| {
                        window.choose_registry_channel(provider.clone(), channel);
                    })
                    .build(kit)
                    .key(channel_key(channel)),
            );
        }
        channels = channels.child(buttons);
    } else if let Some(channel) = chosen {
        channels = channels.child(
            Badge::new(channel.as_str())
                .variant(BadgeVariant::Neutral)
                .build(kit)
                .key(channel_key(channel)),
        );
    }
    if unverified(view, entry) {
        channels = channels.child(
            Badge::new(UNVERIFIED_CHECKSUM)
                .variant(BadgeVariant::Subtle)
                .build(kit)
                .key(UNVERIFIED_KEY),
        );
    }
    channels
}

/// What installs the selected entry: "Install", "Update to vX", the spinner of an install under way, or, while armed,
/// the question a quarantined entry asks first, in the install button's place.
fn primary_action(
    view: &super::ProvidersView,
    entry: &RegistryCatalogEntry,
    kit: &Kit,
) -> Option<El> {
    if !entry.platform_supported {
        return None;
    }
    let browser = &view.registry;
    let c = &kit.c;
    let actions = row().w_full().pt(4.0).gap(8.0).center_y();
    if browser.is_installing(&entry.id) {
        let words = if browser.updating.contains(&entry.id) {
            "Updating…"
        } else {
            "Installing…"
        };
        let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
        return Some(
            actions
                .child(
                    Button::new(words)
                        .variant(ButtonVariant::Loading)
                        .control_size(ControlSize::Regular)
                        .label_with(move |font, ink| {
                            row()
                                .gap(6.0)
                                .center_y()
                                .child(spinner)
                                .child(text(words).font(font).color(ink))
                        })
                        .build(kit)
                        .busy(true)
                        .key(INSTALLING_KEY),
                )
                .child(
                    text("You can go back to the providers; it finishes on its own.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }
    if browser.armed.as_ref() == Some(&entry.id) && entry.quarantine_reason.is_some() {
        let provider = entry.id.clone();
        return Some(
            note_box(c.danger.bg, c.danger.border, kit)
                .key(CONFIRM_KEY)
                .role("group")
                .label(CONFIRM_TITLE)
                .gap(8.0)
                .child(
                    text(CONFIRM_TITLE)
                        .font(kit.ty.ui_medium)
                        .color(c.danger.fg),
                )
                .child(
                    text(CONFIRM_WORDS)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap(),
                )
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            Button::new("Cancel")
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Small)
                                .on_press(|window: &mut Window| {
                                    window.settings.providers.registry.armed = None;
                                })
                                .build(kit)
                                .key(CONFIRM_CANCEL_KEY),
                        )
                        .child(
                            Button::new("Install anyway")
                                .variant(ButtonVariant::Danger)
                                .control_size(ControlSize::Small)
                                .on_press(move |window: &mut Window| {
                                    window.install_registry_entry(provider.clone());
                                })
                                .build(kit)
                                .key(CONFIRM_INSTALL_KEY),
                        ),
                ),
        );
    }
    let button = match RegistryBadge::of(entry) {
        Some(RegistryBadge::Installed) => Button::new("Installed")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Regular)
            .disabled(true),
        Some(RegistryBadge::UpdateAvailable) => {
            Button::new(format!("Update to v{}", entry.version))
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Regular)
                .on_press_tx(runs(SemanticCommandId::RegistryBrowserInstall))
        }
        None => {
            let label = match view.registry_channel(entry) {
                Some(channel) => format!("Install via {channel}"),
                None => "Install".to_owned(),
            };
            Button::new(label)
                .variant(if entry.quarantine_reason.is_some() {
                    ButtonVariant::Warning
                } else {
                    ButtonVariant::Contrast
                })
                .control_size(ControlSize::Regular)
                .on_press_tx(runs(SemanticCommandId::RegistryBrowserInstall))
        }
    };
    Some(actions.child(button.build(kit).key(INSTALL_KEY)))
}
