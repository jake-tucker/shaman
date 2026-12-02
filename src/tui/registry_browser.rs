//! The ACP Registry browser: a searchable list of what the ACP Registry
//! offers, opened over the settings panel's Providers tab and over
//! Onboarding's Providers step alike, beside a pane detailing the entry
//! focus stands on where the box is wide enough.
//!
//! It lists the entries that run on this machine first, badged where one is
//! installed already, and those that do not dimmed at the foot. Each entry
//! installs through its default channel unless the reader cycles to another
//! it offers. A quarantined entry installs only once the reader confirms it,
//! and one whose download publishes no checksum says so, without standing
//! in the way. A catalog read while the ACP Registry could not be reached is
//! offered as what was read last, under a banner saying how old it is.
//!
//! An install runs on the Server however long its download takes, and the
//! browser goes on answering meanwhile: each entry being installed wears a
//! Spinner of its own, and closing the browser leaves the Server to finish.
//! An install begun from Onboarding that lands closes the browser, returning
//! the reader to the step with the new Provider on.

use crate::protocol::{
    AcpChannel, ProviderId, ProviderInventory, RegistryCatalog, RegistryCatalogEntry,
};

use shaman_client_model::provider_management::{
    RegistryAct, RegistryBadge, RegistryEntryState, RegistryPress, act_failed_words, browse,
    checksum_unverified, download_unverified, next_channel, registry_channel,
};

use super::{
    list_window::ListWindow,
    provider_management::{ProviderAsk, ProviderFailure, ProviderManaged, ProviderRequest},
};

/// Which surface opened the browser, which is where it returns the reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BrowserOpening {
    Settings,
    Onboarding,
}

/// The browser, open or not, and the installs it began, which outlive it.
#[derive(Clone, Debug, Default)]
pub(super) struct RegistryBrowser {
    opening: Option<BrowserOpening>,
    query: String,
    /// The catalog last read, kept while a refresh is out so the list stays.
    catalog: Option<RegistryCatalog>,
    /// The read awaited.
    reading: Option<ProviderRequest>,
    /// Why the newest read failed.
    failure: Option<String>,
    /// The entry focus stands on, among those listed for the query.
    focus: usize,
    window: ListWindow,
    /// The channel the reader cycled each entry to, where not its default.
    channels: Vec<(ProviderId, AcpChannel)>,
    /// The quarantined entry whose install the reader asked for once, which
    /// asking again confirms.
    confirming: Option<ProviderId>,
    /// What the newest key said that did nothing, such as an entry this
    /// machine cannot run.
    said: Option<String>,
    installs: Vec<Install>,
}

/// One install or update the browser asked for.
#[derive(Clone, Debug)]
struct Install {
    request: ProviderRequest,
    provider: ProviderId,
    act: RegistryAct,
    state: InstallState,
}

/// Where one install stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum InstallState {
    Installing,
    /// Installed, at this version, its checksum checked or not.
    Installed {
        version: String,
        checksum_unverified: bool,
    },
    /// What its failure says, whole.
    Failed(String),
}

/// What asking to install the focused entry came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum InstallAsked {
    /// Ask the Server to act on the entry under this request.
    Ask {
        request: ProviderRequest,
        provider: ProviderId,
        ask: ProviderAsk,
    },
    /// Nothing is asked yet: the reader must confirm, or the key does nothing.
    Nothing,
}

/// What the browser offers of the catalog, as a frame draws it.
pub(super) struct BrowserView<'a> {
    pub(super) query: &'a str,
    pub(super) entries: Vec<EntryView<'a>>,
    /// Where focus stands among `entries`.
    pub(super) focus: Option<usize>,
    pub(super) window: &'a ListWindow,
    pub(super) banner: Option<Banner<'a>>,
    pub(super) said: Option<&'a str>,
}

/// What the browser says above its list of how it read the catalog.
pub(super) enum Banner<'a> {
    Reading,
    /// What it offers was read when the ACP Registry was last reached, at
    /// `fetched_at_millis`.
    Offline {
        fetched_at_millis: u64,
    },
    /// It could read nothing at all.
    Failed(&'a str),
    /// A refresh failed; what was read before is still offered.
    RefreshFailed(&'a str),
}

/// One entry as a frame draws it.
pub(super) struct EntryView<'a> {
    pub(super) entry: &'a RegistryCatalogEntry,
    pub(super) badge: Option<RegistryBadge>,
    /// The channel an install goes through.
    pub(super) channel: Option<AcpChannel>,
    pub(super) install: Option<&'a InstallState>,
    /// What it offers the reader now, as the shared model has it: waiting on
    /// the reader's word where they asked once to install it while
    /// quarantined.
    pub(super) state: RegistryEntryState,
}

impl EntryView<'_> {
    /// Whether its download goes unchecked through the channel chosen: a
    /// `binary` build publishing no checksum. A package a toolchain fetches is
    /// that toolchain's to check.
    pub(super) fn checksum_unverified(&self) -> bool {
        download_unverified(self.entry, self.channel)
    }
}

impl RegistryBrowser {
    /// Opens the browser over `opening`, its search empty and focus on the
    /// first entry, reading the catalog: what the Server read within the last
    /// few minutes, else afresh. Installs still running stay as they are;
    /// what an earlier one came to is the catalog's to say now, since the
    /// Provider may have been uninstalled since.
    pub(super) fn open(&mut self, opening: BrowserOpening) -> ProviderRequest {
        self.installs
            .retain(|install| install.state == InstallState::Installing);
        self.opening = Some(opening);
        self.query.clear();
        self.focus = 0;
        self.window = ListWindow::default();
        self.window.open();
        self.channels.clear();
        self.confirming = None;
        self.said = None;
        self.failure = None;
        self.read()
    }

    pub(super) fn close(&mut self) {
        self.opening = None;
        self.reading = None;
        self.confirming = None;
        self.said = None;
    }

    pub(super) fn is_open(&self) -> bool {
        self.opening.is_some()
    }

    pub(super) fn opening(&self) -> Option<BrowserOpening> {
        self.opening
    }

    /// Reads the catalog afresh from the ACP Registry, as Refresh and Retry
    /// ask, answering the request it is read under.
    pub(super) fn refresh(&mut self) -> Option<ProviderRequest> {
        self.is_open().then(|| {
            self.said = None;
            self.read()
        })
    }

    /// Reads the catalog again as the Server read it lately, so an install
    /// landing is badged as the catalog has it; nothing while closed.
    pub(super) fn reread(&mut self) -> Option<ProviderRequest> {
        self.is_open().then(|| self.read())
    }

    fn read(&mut self) -> ProviderRequest {
        let request = ProviderRequest::new();
        self.reading = Some(request);
        request
    }

    /// Takes what the read `request` found, where it is the one awaited.
    pub(super) fn adopt_catalog(
        &mut self,
        request: ProviderRequest,
        result: Result<RegistryCatalog, ProviderFailure>,
    ) {
        if self.reading != Some(request) {
            return;
        }
        self.reading = None;
        match result {
            Ok(catalog) => {
                self.catalog = Some(catalog);
                self.failure = None;
            }
            Err(failure) => self.failure = Some(failure.message),
        }
    }

    /// Searches for `text` typed after what is searched for already.
    pub(super) fn insert(&mut self, text: &str) {
        let text = text.replace(['\r', '\n'], "");
        if text.is_empty() {
            return;
        }
        self.query.push_str(&text);
        self.searched();
    }

    pub(super) fn delete_backward(&mut self) {
        if self.query.pop().is_some() {
            self.searched();
        }
    }

    fn searched(&mut self) {
        self.focus = 0;
        self.confirming = None;
        self.said = None;
        self.window.reveal();
    }

    pub(super) fn select_previous(&mut self) {
        self.move_focus(-1);
    }

    pub(super) fn select_next(&mut self) {
        self.move_focus(1);
    }

    fn move_focus(&mut self, distance: isize) {
        let listed = self.listed().len();
        if listed == 0 {
            return;
        }
        self.focus =
            (self.focus.min(listed - 1) as isize + distance).rem_euclid(listed as isize) as usize;
        self.confirming = None;
        self.said = None;
        self.window.reveal();
    }

    /// Takes back the question a quarantined entry asks before it installs.
    pub(super) fn cancel_confirming(&mut self) {
        self.confirming = None;
    }

    /// Cycles the focused entry to the next channel it offers, wrapping.
    /// `inventory` says which channel an installed entry is on.
    pub(super) fn cycle_channel(&mut self, inventory: Option<&ProviderInventory>) {
        let Some(entry) = self.focused() else {
            return;
        };
        if entry.available_channels.len() < 2 {
            return;
        }
        let id = entry.id.clone();
        let Some(next) = next_channel(entry, self.channel_of(entry, inventory)) else {
            return;
        };
        self.channels.retain(|(provider, _)| *provider != id);
        self.channels.push((id, next));
        self.confirming = None;
        self.said = None;
    }

    /// Asks to install the focused entry, or to update it where an update is
    /// available, through the channel the reader cycled to, if any. A
    /// quarantined entry needs asking twice; one this machine cannot run, one
    /// installing already, and one up to date ask nothing.
    pub(super) fn install(&mut self, inventory: Option<&ProviderInventory>) -> InstallAsked {
        let Some(entry) = self.focused() else {
            return InstallAsked::Nothing;
        };
        let provider = entry.id.clone();
        // Installed from here since the catalog was read: what the catalog
        // says of it is out of date until it is read again.
        if let Some(InstallState::Installed { .. }) = self.install_of(&provider) {
            self.said = Some(format!("{} is installed", entry.name));
            return InstallAsked::Nothing;
        }
        let state = self.state_of(entry);
        let press = state.press(entry, self.chosen_channel(&provider), inventory);
        let (act, channel) = match press {
            RegistryPress::Nothing => {
                self.said = match state {
                    RegistryEntryState::Unsupported => {
                        Some(format!("{} is not available for this platform", entry.name))
                    }
                    RegistryEntryState::UpToDate => {
                        Some(format!("{} is installed and up to date", entry.name))
                    }
                    _ => None,
                };
                return InstallAsked::Nothing;
            }
            RegistryPress::Arm => {
                self.confirming = Some(provider);
                self.said = None;
                return InstallAsked::Nothing;
            }
            RegistryPress::Ask { act, channel } => (act, channel),
        };
        self.confirming = None;
        self.said = None;
        let request = ProviderRequest::new();
        self.installs.retain(|install| install.provider != provider);
        self.installs.push(Install {
            request,
            provider: provider.clone(),
            act,
            state: InstallState::Installing,
        });
        let ask = match act {
            RegistryAct::Install => ProviderAsk::Install { channel },
            RegistryAct::Update => ProviderAsk::Update { channel },
        };
        InstallAsked::Ask {
            request,
            provider,
            ask,
        }
    }

    /// What `entry` offers the reader now.
    fn state_of(&self, entry: &RegistryCatalogEntry) -> RegistryEntryState {
        let running = self
            .installs
            .iter()
            .find(|install| {
                install.provider == entry.id && install.state == InstallState::Installing
            })
            .map(|install| install.act);
        RegistryEntryState::of(entry, running, self.confirming.as_ref() == Some(&entry.id))
    }

    /// Takes what the Server made of the act `request`, where the browser
    /// asked it, answering whether it was an install that landed while the
    /// browser stood over Onboarding — which closes it, the reader's errand
    /// there done.
    pub(super) fn settle(
        &mut self,
        request: ProviderRequest,
        result: &Result<ProviderManaged, ProviderFailure>,
    ) -> Option<Settled> {
        let install = self
            .installs
            .iter_mut()
            .find(|install| install.request == request)?;
        install.state = match result {
            Ok(ProviderManaged::Installed(installed)) => InstallState::Installed {
                version: installed.version.clone(),
                checksum_unverified: checksum_unverified(installed),
            },
            Ok(ProviderManaged::Updated(update)) => InstallState::Installed {
                version: update.install.version.clone(),
                checksum_unverified: checksum_unverified(&update.install),
            },
            Ok(_) => return None,
            Err(failure) => InstallState::Failed(act_failed_words(
                install.act.verb(),
                &failure.message,
                failure.is_conflict(),
            )),
        };
        let landed = matches!(install.state, InstallState::Installed { .. });
        // A failure no one is shown, the browser having closed, is the
        // caller's to say elsewhere.
        let unseen_failure = match (&install.state, self.opening) {
            (InstallState::Failed(failure), None) => {
                Some((install.provider.clone(), failure.clone()))
            }
            _ => None,
        };
        Some(Settled {
            landed,
            returns_to_onboarding: landed && self.opening == Some(BrowserOpening::Onboarding),
            unseen_failure,
        })
    }

    /// The browser as a frame draws it.
    /// `inventory` says which channel an installed entry is on.
    pub(super) fn view(&self, inventory: Option<&ProviderInventory>) -> BrowserView<'_> {
        let listed = self.listed();
        let focus = (!listed.is_empty()).then(|| self.focus.min(listed.len() - 1));
        let entries = listed
            .into_iter()
            .map(|entry| EntryView {
                entry,
                badge: RegistryBadge::of(entry),
                channel: self.channel_of(entry, inventory),
                install: self.install_of(&entry.id),
                state: self.state_of(entry),
            })
            .collect();
        let banner = match (&self.catalog, &self.failure, self.reading) {
            (None, _, Some(_)) => Some(Banner::Reading),
            (None, Some(failure), None) => Some(Banner::Failed(failure)),
            (Some(_), Some(failure), None) => Some(Banner::RefreshFailed(failure)),
            (Some(catalog), _, _) if catalog.stale => Some(Banner::Offline {
                fetched_at_millis: catalog.fetched_at_millis,
            }),
            _ => None,
        };
        BrowserView {
            query: &self.query,
            entries,
            focus,
            window: &self.window,
            banner,
            said: self.said.as_deref(),
        }
    }

    /// Whether some install is still running, which keeps the Spinner going.
    pub(super) fn is_installing(&self) -> bool {
        self.is_open()
            && self
                .installs
                .iter()
                .any(|install| install.state == InstallState::Installing)
    }

    /// The entries listed for the query, in listing order.
    fn listed(&self) -> Vec<&RegistryCatalogEntry> {
        self.catalog
            .as_ref()
            .map(|catalog| browse(catalog, &self.query))
            .unwrap_or_default()
    }

    fn focused(&self) -> Option<&RegistryCatalogEntry> {
        let listed = self.listed();
        let focus = self.focus.min(listed.len().checked_sub(1)?);
        listed.get(focus).copied()
    }

    /// The channel an install of `entry` goes through: the one the reader
    /// cycled to, else the one it is installed from, else its default, else
    /// the first it offers.
    fn channel_of(
        &self,
        entry: &RegistryCatalogEntry,
        inventory: Option<&ProviderInventory>,
    ) -> Option<AcpChannel> {
        registry_channel(entry, self.chosen_channel(&entry.id), inventory)
    }

    /// The channel the reader cycled `provider` to, where they did.
    fn chosen_channel(&self, provider: &ProviderId) -> Option<AcpChannel> {
        self.channels
            .iter()
            .find(|(cycled, _)| cycled == provider)
            .map(|(_, channel)| *channel)
    }

    fn install_of(&self, provider: &ProviderId) -> Option<&InstallState> {
        self.installs
            .iter()
            .find(|install| install.provider == *provider)
            .map(|install| &install.state)
    }
}

/// What an act the browser asked came to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Settled {
    /// Whether it installed or updated the Provider.
    pub(super) landed: bool,
    /// Whether that closes the browser, having stood over Onboarding.
    pub(super) returns_to_onboarding: bool,
    /// The Provider whose install failed after the browser closed, and why.
    pub(super) unseen_failure: Option<(ProviderId, String)>,
}
