//! The ACP Registry browser (spec #919, Slice G): the Providers tab's subview listing what the ACP Registry offers,
//! from which a reader installs, or updates, an ACP Provider without leaving the settings sheet.
//!
//! It reads the Server's `GET /v1/providers/registry` as it opens, and afresh (`?refresh=true`) where the reader asks.
//! The left pane searches it live by name, ID and description and lists it as `shaman-client-model`'s
//! [`provider_management::browse`] orders it, what runs on this machine first and what does not dimmed at the foot, each
//! row badged `Update available`, `Installed` or `Quarantined`, or spinning while it installs. The right pane is the
//! selected entry's: its channel, chosen among those it offers, the cue that its download goes unchecked where the ACP
//! Registry publishes no checksum for it, why it is quarantined, and what installs it. Installing a quarantined entry
//! asks first, the question standing where the install button stood until it is answered.
//!
//! What each entry offers is one [`EntryState`], which its row, its details and the install command all read. An
//! install is the reader's to start and the Server's to finish: several may run at once, each spinning on its own row,
//! and the reader may step back to the Providers, or shut the sheet, while they do; each answer is taken as it lands.
//! Reads of the ACP Registry are coalesced as the Providers' are: one in flight, and at most one owed behind it. Where
//! the ACP Registry cannot be reached, the browser offers what the Server read of it last under a banner saying how old
//! that is, with "Refresh".

use std::collections::HashMap;

use rune::{Cursor, El, KeyEvent, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit, Spinner, TextInput};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::provider_management::{self, RegistryBadge};
use shaman_protocol::{
    AcpChannel, ProviderId, RegistryCatalog, RegistryCatalogEntry, RegistryInstall, RegistryUpdate,
};

use super::{FOOTER_HEIGHT, Geometry, ProvidersSubject, SUBVIEW_KEY, providers_ask, runs, runs_on};
use crate::chords::{ListStep, list_step};
use crate::controls::{busy_button, sentence_case};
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

/// What the details explain of a download the ACP Registry publishes no checksum for, beside
/// [`provider_management::UNVERIFIED_CHECKSUM`].
pub(crate) const UNVERIFIED_EXPLAINED: &str = "The ACP registry publishes no checksum for this build, so Shaman can't \
     check the download. You can still install it.";

/// Whether an act from the browser installs an entry afresh or updates one installed already.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InstallKind {
    Install,
    Update,
}

impl InstallKind {
    /// What the busy button says while it runs.
    const fn running(self) -> &'static str {
        match self {
            Self::Install => "Installing…",
            Self::Update => "Updating…",
        }
    }

    /// The verb a failure is told with.
    const fn verb(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
        }
    }

    /// What asks before a quarantined entry is installed or updated, and what answers yes.
    pub(crate) const fn confirm_title(self) -> &'static str {
        match self {
            Self::Install => "Install it anyway?",
            Self::Update => "Update it anyway?",
        }
    }

    const fn confirm_words(self) -> &'static str {
        match self {
            Self::Install => {
                "Install it only if you trust this release despite why the ACP registry quarantined it."
            }
            Self::Update => {
                "Update to it only if you trust this release despite why the ACP registry quarantined it."
            }
        }
    }

    pub(crate) const fn confirm_action(self) -> &'static str {
        match self {
            Self::Install => "Install anyway",
            Self::Update => "Update anyway",
        }
    }
}

/// An install or an update in flight, under the request it was asked with.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InFlight {
    request_id: u64,
    kind: InstallKind,
}

/// What an entry offers the reader now, which its row, its details and the install command all read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EntryState {
    /// An install or update of it is in flight.
    Running(InstallKind),
    /// No build of it runs on this machine.
    Unsupported,
    /// Installed at the version offered.
    UpToDate,
    /// Quarantined, its install or update waiting on the reader's word.
    Armed(InstallKind),
    /// Installed afresh, or updated, at the reader's press.
    Offered(InstallKind),
}

impl EntryState {
    /// Whether the reader may still choose the channel it goes through.
    fn chooses_channel(self) -> bool {
        matches!(self, Self::Armed(_) | Self::Offered(_))
    }
}

/// How an install or an update the reader started from the browser ended.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Outcome {
    Done(String),
    Failed(InstallKind, ProviderFailure),
}

/// The time now, in milliseconds since the Unix epoch, which how old what was read is told against.
fn system_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// What the window holds of the ACP Registry browser. It outlives the subview, and what is in flight outlives the
/// sheet, so an install started in it still spins there as the reader comes back and its answer is taken as it lands.
#[derive(Clone, Debug)]
pub(crate) struct RegistryBrowser {
    catalog: Option<RegistryCatalog>,
    /// The read in flight, while one is, and whether it reads the ACP Registry afresh.
    reading: Option<(u64, bool)>,
    /// Whether another read is owed once the one in flight answers: an install landed while it ran.
    read_owed: bool,
    read_failure: Option<String>,
    pub(crate) search: TextEdit,
    selected: Option<ProviderId>,
    /// The channel the reader chose for an entry, where they chose one over the one it would take.
    channels: HashMap<ProviderId, AcpChannel>,
    /// The quarantined entry whose install waits on the reader's word.
    armed: Option<ProviderId>,
    /// Installs and updates in flight, each by the entry it is of.
    installing: HashMap<ProviderId, InFlight>,
    outcomes: HashMap<ProviderId, Outcome>,
    /// The clock how old what was read is told against.
    clock: fn() -> u64,
}

impl Default for RegistryBrowser {
    fn default() -> Self {
        Self {
            catalog: None,
            reading: None,
            read_owed: false,
            read_failure: None,
            search: TextEdit::default(),
            selected: None,
            channels: HashMap::new(),
            armed: None,
            installing: HashMap::new(),
            outcomes: HashMap::new(),
            clock: system_millis,
        }
    }
}

impl RegistryBrowser {
    /// The entries listed for the search typed, in listing order.
    fn listed(&self) -> Vec<&RegistryCatalogEntry> {
        self.catalog
            .as_ref()
            .map(|catalog| provider_management::browse(catalog, &self.search.text))
            .unwrap_or_default()
    }

    /// The entry the details show among `listed`: the one chosen where it is still listed, else the first.
    fn selected_in<'a>(
        &self,
        listed: &[&'a RegistryCatalogEntry],
    ) -> Option<&'a RegistryCatalogEntry> {
        self.selected
            .as_ref()
            .and_then(|selected| listed.iter().copied().find(|entry| entry.id == *selected))
            .or_else(|| listed.first().copied())
    }

    /// The entry the details show.
    pub(crate) fn selected_entry(&self) -> Option<&RegistryCatalogEntry> {
        self.selected_in(&self.listed())
    }

    /// The entry the catalog lists by `provider`, whatever the search.
    fn entry(&self, provider: &ProviderId) -> Option<&RegistryCatalogEntry> {
        self.catalog
            .as_ref()?
            .entries
            .iter()
            .find(|entry| entry.id == *provider)
    }

    /// What `entry` offers the reader now.
    pub(crate) fn state_of(&self, entry: &RegistryCatalogEntry) -> EntryState {
        if let Some(in_flight) = self.installing.get(&entry.id) {
            return EntryState::Running(in_flight.kind);
        }
        if !entry.platform_supported {
            return EntryState::Unsupported;
        }
        let kind = match RegistryBadge::of(entry) {
            Some(RegistryBadge::Installed) => return EntryState::UpToDate,
            Some(RegistryBadge::UpdateAvailable) => InstallKind::Update,
            None => InstallKind::Install,
        };
        if entry.quarantine_reason.is_some() && self.armed.as_ref() == Some(&entry.id) {
            EntryState::Armed(kind)
        } else {
            EntryState::Offered(kind)
        }
    }

    /// Asks for what the ACP Registry offers, afresh where `refresh` asks; where a read is in flight already, it owes
    /// another instead.
    fn begin_read(&mut self, request_id: impl FnOnce() -> u64, refresh: bool) -> Option<Ask> {
        if self.reading.is_some() {
            self.read_owed = true;
            return None;
        }
        let request_id = request_id();
        self.reading = Some((request_id, refresh));
        Some(providers_ask(ProvidersRequest::ReadRegistry {
            request_id,
            refresh,
        }))
    }

    /// Forgets what the reader chose as the sheet shuts, keeping what is in flight to take as it answers and the
    /// catalog last read to show while the next read runs.
    pub(crate) fn shut(&mut self) {
        self.search = TextEdit::default();
        self.selected = None;
        self.channels.clear();
        self.armed = None;
        self.read_failure = None;
    }

    /// Forgets everything but the catalog last read, as the Server is attached again and nothing asked of it before
    /// will answer.
    pub(crate) fn clear_transient(&mut self) {
        *self = Self {
            catalog: self.catalog.take(),
            clock: self.clock,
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
        self.installing.insert(
            ProviderId::new(provider),
            InFlight {
                request_id: 0,
                kind: InstallKind::Install,
            },
        );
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

    /// Tells how old what was read is against `clock`, for a test.
    #[cfg(test)]
    pub(crate) fn pose_clock(&mut self, clock: fn() -> u64) {
        self.clock = clock;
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
    /// The channel an install or update of `entry` goes through, as the shared model resolves it.
    pub(crate) fn registry_channel(&self, entry: &RegistryCatalogEntry) -> Option<AcpChannel> {
        provider_management::registry_channel(
            entry,
            self.registry.channels.get(&entry.id).copied(),
            self.inventory.as_ref(),
        )
    }

    /// The read of the ACP Registry to ask now, coalesced with any in flight.
    fn begin_registry_read(&mut self, refresh: bool) -> Option<Ask> {
        let next_request_id = &mut self.next_request_id;
        self.registry.begin_read(
            || {
                let id = *next_request_id;
                *next_request_id = next_request_id.wrapping_add(1).max(1);
                id
            },
            refresh,
        )
    }
}

impl Window {
    /// Opens the ACP Registry browser, reading what the ACP Registry offers now unless a read is in flight already.
    pub(crate) fn open_registry_browser(&mut self, tx: &mut Tx) {
        self.open_providers_subview(super::ProvidersSubview::Registry, tx);
        if self.settings.providers.registry.reading.is_none() {
            self.read_registry(false);
        }
    }

    /// Asks for what the ACP Registry offers, afresh where `refresh` asks.
    fn read_registry(&mut self, refresh: bool) {
        let asks = self
            .settings
            .providers
            .begin_registry_read(refresh)
            .into_iter()
            .collect();
        self.reply(asks);
    }

    /// Answers the browser's semantic commands while it is open, answering whether `command` was one of them.
    pub(crate) fn run_registry_command(
        &mut self,
        command: SemanticCommandId,
        subject: ProvidersSubject,
    ) -> bool {
        match (command, subject) {
            (SemanticCommandId::RegistryBrowserRefresh, _) => self.read_registry(true),
            (SemanticCommandId::RegistryBrowserInstall, _) => self.install_selected_entry(),
            (SemanticCommandId::RegistryBrowserInstallCancel, _) => {
                self.settings.providers.registry.armed = None;
            }
            (SemanticCommandId::RegistryBrowserChannelCycle, _) => self.cycle_selected_channel(),
            (
                SemanticCommandId::RegistryBrowserChannelChoose,
                ProvidersSubject::Channel(channel),
            ) => {
                self.choose_selected_channel(channel);
            }
            _ => return false,
        }
        true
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
        let listed = browser.listed();
        if listed.is_empty() {
            return;
        }
        let current = browser
            .selected_in(&listed)
            .and_then(|selected| listed.iter().position(|entry| entry.id == selected.id))
            .unwrap_or(0);
        let next = match step {
            ListStep::Previous => current.saturating_sub(1),
            ListStep::Next => (current + 1).min(listed.len() - 1),
        };
        let provider = listed[next].id.clone();
        self.select_registry_entry(provider, tx, true);
    }

    /// Chooses `channel` for the selected entry's install, where it offers that channel and may still choose.
    fn choose_selected_channel(&mut self, channel: AcpChannel) {
        let browser = &self.settings.providers.registry;
        let Some(entry) = browser.selected_entry() else {
            return;
        };
        if !browser.state_of(entry).chooses_channel()
            || !entry.available_channels.contains(&channel)
        {
            return;
        }
        let provider = entry.id.clone();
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
        if let Some(next) = provider_management::next_channel(entry, view.registry_channel(entry)) {
            self.choose_selected_channel(next);
        }
    }

    /// What the selected entry's primary action does: installs it, or updates it where an update is offered; where
    /// the ACP Registry has quarantined it, the first press asks and the second, the reader's word, goes ahead.
    fn install_selected_entry(&mut self) {
        let browser = &self.settings.providers.registry;
        let Some(entry) = browser.selected_entry() else {
            return;
        };
        let provider = entry.id.clone();
        match browser.state_of(entry) {
            EntryState::Offered(_) if entry.quarantine_reason.is_some() => {
                self.settings.providers.registry.armed = Some(provider);
            }
            EntryState::Offered(_) | EntryState::Armed(_) => self.install_registry_entry(provider),
            EntryState::Running(_) | EntryState::Unsupported | EntryState::UpToDate => {}
        }
    }

    /// Installs `provider`, or updates it where it is installed already, through the channel it goes through.
    fn install_registry_entry(&mut self, provider: ProviderId) {
        let view = &self.settings.providers;
        let Some(entry) = view.registry.entry(&provider) else {
            return;
        };
        let (EntryState::Offered(kind) | EntryState::Armed(kind)) = view.registry.state_of(entry)
        else {
            return;
        };
        let channel = match kind {
            // An update keeps to the channel installed from unless the reader chose another.
            InstallKind::Update => view.registry.channels.get(&provider).copied(),
            InstallKind::Install => view.registry_channel(entry),
        };
        let request_id = self.settings.providers.take_request_id();
        let browser = &mut self.settings.providers.registry;
        browser.armed = None;
        browser.outcomes.remove(&provider);
        browser
            .installing
            .insert(provider.clone(), InFlight { request_id, kind });
        let request = match kind {
            InstallKind::Update => ProvidersRequest::Update {
                request_id,
                provider,
                channel,
            },
            InstallKind::Install => ProvidersRequest::Install {
                request_id,
                provider,
                channel,
            },
        };
        self.reply(vec![providers_ask(request)]);
    }

    /// Takes the answer to a read of the ACP Registry, answering the read owed behind it, where one is.
    pub(crate) fn take_registry_read(
        &mut self,
        request_id: u64,
        result: Result<RegistryCatalog, ProviderFailure>,
    ) -> Vec<Ask> {
        let browser = &mut self.settings.providers.registry;
        if browser.reading.map(|(id, _)| id) != Some(request_id) {
            return Vec::new();
        }
        browser.reading = None;
        match result {
            Ok(catalog) => {
                browser.catalog = Some(catalog);
                browser.read_failure = None;
            }
            Err(failure) => browser.read_failure = Some(failure.message),
        }
        if std::mem::take(&mut browser.read_owed) {
            return self
                .settings
                .providers
                .begin_registry_read(false)
                .into_iter()
                .collect();
        }
        Vec::new()
    }

    /// Takes the answer to an install or update the browser started, answering the asks it owes: where the Providers
    /// are on show, the ACP Registry and the Providers read again, so the entry wears its badge and the Provider is
    /// listed. Where the sheet is shut, each is read as it is next shown.
    pub(crate) fn take_registry_install(
        &mut self,
        tx: &mut Tx,
        request_id: u64,
        provider: ProviderId,
        result: Result<String, ProviderFailure>,
    ) -> Vec<Ask> {
        let browser = &mut self.settings.providers.registry;
        let Some(in_flight) = browser
            .installing
            .get(&provider)
            .copied()
            .filter(|in_flight| in_flight.request_id == request_id)
        else {
            return Vec::new();
        };
        browser.installing.remove(&provider);
        let outcome = match result {
            Ok(note) => {
                tx.announce(note.clone(), LiveRegion::Polite);
                Outcome::Done(note)
            }
            Err(failure) => Outcome::Failed(in_flight.kind, failure),
        };
        browser.outcomes.insert(provider, outcome);
        if !self.providers_shown() {
            return Vec::new();
        }
        let view = &mut self.settings.providers;
        view.begin_registry_read(false)
            .into_iter()
            .chain(view.begin_read())
            .collect()
    }

    /// Whether `request_id` is an update the browser started of `provider`.
    pub(crate) fn registry_update_in_flight(&self, request_id: u64, provider: &ProviderId) -> bool {
        self.settings
            .providers
            .registry
            .installing
            .get(provider)
            .is_some_and(|in_flight| {
                in_flight.request_id == request_id && in_flight.kind == InstallKind::Update
            })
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
    let listed = browser.listed();
    let selected = browser.selected_in(&listed);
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
        .child(search_bar(browser, kit))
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
                .child(list_rows(browser, &listed, selected, kit)),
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
        .child(detail_content(window, selected, kit));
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

/// "Refresh", or what it says while it reads afresh.
fn refresh_button(
    browser: &RegistryBrowser,
    variant: ButtonVariant,
    size: ControlSize,
    kit: &Kit,
) -> El {
    let refreshing = browser.reading.is_some_and(|(_, refresh)| refresh);
    Button::new(if refreshing {
        "Refreshing…"
    } else {
        "Refresh"
    })
    .variant(variant)
    .control_size(size)
    .disabled(refreshing)
    .on_press_tx(runs(SemanticCommandId::RegistryBrowserRefresh))
    .build(kit)
}

/// The banner saying the ACP Registry could not be reached and how old what is shown is, with "Refresh".
fn offline_banner(browser: &RegistryBrowser, kit: &Kit) -> Option<El> {
    let catalog = browser.catalog.as_ref().filter(|catalog| catalog.stale)?;
    let c = &kit.c;
    let ago = provider_management::read_ago(catalog.fetched_at_millis, (browser.clock)());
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
                refresh_button(browser, ButtonVariant::Outline, ControlSize::Mini, kit)
                    .key(OFFLINE_REFRESH_KEY),
            ),
    )
}

/// The live search over the list, its clear button only while there is something to clear, beside "Refresh" unless
/// the offline banner offers it.
fn search_bar(browser: &RegistryBrowser, kit: &Kit) -> El {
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
    let bar = row()
        .w_full()
        .h(SEARCH_HEIGHT)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .child(search.build(kit).key(SEARCH_KEY).grow(1.0).min_w(0.0));
    if browser
        .catalog
        .as_ref()
        .is_some_and(|catalog| catalog.stale)
    {
        return bar;
    }
    bar.child(
        refresh_button(browser, ButtonVariant::Ghost, ControlSize::Small, kit).key(REFRESH_KEY),
    )
}

/// The list's rows, or what stands in for them before the ACP Registry is read.
fn list_rows(
    browser: &RegistryBrowser,
    listed: &[&RegistryCatalogEntry],
    selected: Option<&RegistryCatalogEntry>,
    kit: &Kit,
) -> El {
    let c = &kit.c;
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
    let total = listed.len();
    for (index, entry) in listed.iter().enumerate() {
        rows = rows.child(list_row(
            browser,
            entry,
            selected.is_some_and(|selected| selected.id == entry.id),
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
    match browser.state_of(entry) {
        EntryState::Running(_) => {
            badges = badges.child(
                Spinner::new()
                    .size(12.0)
                    .color(c.text_accent)
                    .build(kit)
                    .label("Installing"),
            );
            described.push("installing");
        }
        EntryState::Unsupported => {
            badges = badges.child(text("Unsupported").font(kit.ty.small).color(c.text_faint));
            described.push("unsupported");
        }
        EntryState::UpToDate | EntryState::Armed(_) | EntryState::Offered(_) => {
            if entry.quarantine_reason.is_some() {
                badges = badges.child(warning_pill(QUARANTINED, kit));
                described.push("quarantined");
            }
            if let Some(badge) = RegistryBadge::of(entry) {
                let variant = match badge {
                    RegistryBadge::UpdateAvailable => BadgeVariant::Accent,
                    RegistryBadge::Installed => BadgeVariant::Subtle,
                };
                badges = badges.child(
                    Badge::new(sentence_case(badge.label()))
                        .variant(variant)
                        .build(kit),
                );
                described.push(badge.label());
            }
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
fn detail_content(window: &Window, selected: Option<&RegistryCatalogEntry>, kit: &Kit) -> El {
    let c = &kit.c;
    let view = &window.settings.providers;
    let browser = &view.registry;
    let Some(entry) = selected else {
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
    let state = browser.state_of(entry);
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
    if state == EntryState::Unsupported {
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
    let channel = view.registry_channel(entry);
    let unverified = provider_management::download_unverified(entry, channel);
    if state != EntryState::Unsupported {
        content = content.child(channel_row(entry, channel, state, unverified, kit));
        if unverified {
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
        Some(Outcome::Failed(kind, failure)) => {
            content = content.child(
                note_box(c.danger.bg, c.danger.border, kit)
                    .key(OUTCOME_KEY)
                    .child(
                        text(format!("Couldn't {} it. {}", kind.verb(), failure.message))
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
    if let Some(action) = primary_action(entry, channel, state, kit) {
        content = content.child(action);
    }
    content
}

/// The channel an install goes through: a button for each where the entry offers more than one, disabled once there
/// is nothing left to choose it for, beside the cue that the download goes unchecked.
fn channel_row(
    entry: &RegistryCatalogEntry,
    chosen: Option<AcpChannel>,
    state: EntryState,
    unverified: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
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
            buttons = buttons.child(
                Button::new(channel.as_str())
                    .variant(if on {
                        ButtonVariant::Contrast
                    } else {
                        ButtonVariant::Outline
                    })
                    .control_size(ControlSize::Small)
                    .disabled(!state.chooses_channel())
                    .on_press_tx(runs_on(
                        SemanticCommandId::RegistryBrowserChannelChoose,
                        ProvidersSubject::Channel(channel),
                    ))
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
    if unverified {
        channels = channels.child(
            Badge::new(sentence_case(provider_management::UNVERIFIED_CHECKSUM))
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
    entry: &RegistryCatalogEntry,
    channel: Option<AcpChannel>,
    state: EntryState,
    kit: &Kit,
) -> Option<El> {
    let c = &kit.c;
    let actions = row().w_full().pt(4.0).gap(8.0).center_y();
    let quarantined = entry.quarantine_reason.is_some();
    let offer = |label: String, kind_variant: ButtonVariant| {
        Button::new(label)
            .variant(if quarantined {
                ButtonVariant::Warning
            } else {
                kind_variant
            })
            .control_size(ControlSize::Regular)
            .on_press_tx(runs(SemanticCommandId::RegistryBrowserInstall))
            .build(kit)
            .key(INSTALL_KEY)
    };
    let button = match state {
        EntryState::Unsupported => return None,
        EntryState::Running(kind) => {
            return Some(
                actions
                    .child(busy_button(kind.running(), ControlSize::Regular, kit).key(INSTALLING_KEY))
                    .child(
                        text("You can go back to the providers or close settings; it finishes on its own.")
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
        EntryState::Armed(kind) => {
            return Some(
                note_box(c.danger.bg, c.danger.border, kit)
                    .key(CONFIRM_KEY)
                    .role("group")
                    .label(kind.confirm_title())
                    .gap(8.0)
                    .child(
                        text(kind.confirm_title())
                            .font(kit.ty.ui_medium)
                            .color(c.danger.fg),
                    )
                    .child(
                        text(kind.confirm_words())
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
                                    .on_press_tx(runs(
                                        SemanticCommandId::RegistryBrowserInstallCancel,
                                    ))
                                    .build(kit)
                                    .key(CONFIRM_CANCEL_KEY),
                            )
                            .child(
                                Button::new(kind.confirm_action())
                                    .variant(ButtonVariant::Danger)
                                    .control_size(ControlSize::Small)
                                    .on_press_tx(runs(SemanticCommandId::RegistryBrowserInstall))
                                    .build(kit)
                                    .key(CONFIRM_INSTALL_KEY),
                            ),
                    ),
            );
        }
        EntryState::UpToDate => Button::new("Installed")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Regular)
            .disabled(true)
            .build(kit)
            .key(INSTALL_KEY),
        EntryState::Offered(InstallKind::Update) => offer(
            format!("Update to v{}", entry.version),
            ButtonVariant::Contrast,
        ),
        EntryState::Offered(InstallKind::Install) => {
            let label = match channel {
                Some(channel) => format!("Install via {channel}"),
                None => "Install".to_owned(),
            };
            offer(label, ButtonVariant::Contrast)
        }
    };
    Some(actions.child(button))
}
