//! What a settings surface makes of the Providers its own Server hosts, as
//! `GET /v1/providers` lists them (ADR-0091): which group each stands in and
//! in what order, the words for where it runs from and what it overrides, how
//! its Availability reads, the Setting changes that turn it on or set its
//! Approval Posture, and what removing it does.
//!
//! The words are plain text a reader is shown as is: what a Provider's own
//! Availability check says may carry Markdown backticks, which no surface
//! here renders, so they are taken out. An ACP Provider's `env` is never read
//! here: a surface shows the key names its launch outline carries, and the
//! values stay with the form that edits a definition by hand.
//!
//! Beside the inventory it reads the ACP Registry as a browser lists it —
//! searched, ordered, badged and its channels cycled — and drafts the
//! definition of a Provider the user writes by hand, judged as the Server
//! judges one. A draft holds `env` values for the form editing it, and tells
//! them to no `Debug` output.

use std::{borrow::Cow, fmt};

use shaman_protocol::{
    AcpChannel, AcpEnv, AcpLaunch, AcpLaunchOutline, AcpPermissions, AcpProviderPin,
    ApprovalPosture, EffectiveSettings, ManualAcpProvider, NATIVE_PROVIDER_IDS,
    ProviderCatalogStatus, ProviderId, ProviderInventory, ProviderInventoryEntry, ProviderKind,
    ProviderSource, RegistryCatalog, RegistryCatalogEntry, RegistryInstall, RegistryUpdate,
    SettingMutation,
    settings::{
        AcpProviderSetting, SCHEMA, SettingDescriptor, SettingGroup, keys, provider_enablement,
        provider_settings,
    },
};

/// The group of a Providers list an entry stands in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderGroup {
    /// A Native Provider, or an ACP Provider the user chose: installed,
    /// defined by hand, or found on this machine and turned on.
    Configured,
    /// Found on this machine by Shaman alone and never turned on, which
    /// Shaman leaves alone until the user does.
    Detected,
}

impl ProviderGroup {
    /// The group's heading.
    pub const fn heading(self) -> &'static str {
        match self {
            Self::Configured => "Configured providers",
            Self::Detected => "Detected on this machine",
        }
    }
}

/// The group `entry` stands in. Its source alone decides, not its kind: only
/// an ACP Provider is ever found on this machine, a Native Provider's source
/// being Native, and an entry of a kind this build does not know that was
/// found here is left alone until turned on like any other (ADR-0091), so a
/// kind check would say nothing more and could only let such an entry run
/// unchosen.
pub fn group_of(entry: &ProviderInventoryEntry) -> ProviderGroup {
    if entry.source == ProviderSource::AutoDetected && !entry.enabled {
        ProviderGroup::Detected
    } else {
        ProviderGroup::Configured
    }
}

/// An inventory's Providers as a list shows them, each group in order: the
/// Native Providers as `codex`, `copilot`, `claude`, then every ACP Provider
/// by ID.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct ProvidersListed<'a> {
    pub configured: Vec<&'a ProviderInventoryEntry>,
    pub detected: Vec<&'a ProviderInventoryEntry>,
}

impl<'a> ProvidersListed<'a> {
    /// Every entry, top to bottom, the configured first.
    pub fn in_order(&self) -> impl Iterator<Item = &'a ProviderInventoryEntry> + '_ {
        self.configured.iter().chain(self.detected.iter()).copied()
    }
}

/// `inventory`'s Providers grouped and ordered as a list shows them.
pub fn listed(inventory: &ProviderInventory) -> ProvidersListed<'_> {
    let mut entries = inventory.providers.iter().collect::<Vec<_>>();
    entries.sort_by(|left, right| listing_order(left).cmp(&listing_order(right)));
    let (configured, detected) = entries
        .into_iter()
        .partition(|entry| group_of(entry) == ProviderGroup::Configured);
    ProvidersListed {
        configured,
        detected,
    }
}

fn listing_order(entry: &ProviderInventoryEntry) -> (usize, &str) {
    let native = NATIVE_PROVIDER_IDS
        .iter()
        .position(|native| *native == entry.id.as_str())
        .unwrap_or(NATIVE_PROVIDER_IDS.len());
    (native, entry.id.as_str())
}

/// Where `entry` runs from, in words: `Native`, `Manual`, `Registry v1.2.0 ·
/// npx`, or `Detected`.
pub fn source_words(entry: &ProviderInventoryEntry) -> String {
    match entry.source {
        ProviderSource::Native => "Native".to_owned(),
        ProviderSource::Manual => "Manual".to_owned(),
        ProviderSource::Registry => match &entry.registry {
            Some(install) => format!("Registry v{} · {}", install.version, install.channel),
            None => "Registry".to_owned(),
        },
        ProviderSource::AutoDetected => "Detected".to_owned(),
    }
}

/// What `entry`'s source overrides, a line each, in the order one would take
/// its place: `Overrides registry v1.2.0`, `Overrides detected binary`.
pub fn shadowed_words(entry: &ProviderInventoryEntry) -> Vec<String> {
    entry
        .shadowed
        .iter()
        .filter_map(|shadowed| overrides_words(entry, *shadowed))
        .collect()
}

/// What standing over `entry`'s `source` is called: none for a Native
/// Provider, which nothing stands over.
fn overrides_words(entry: &ProviderInventoryEntry, source: ProviderSource) -> Option<String> {
    match source {
        ProviderSource::Registry => Some(match &entry.registry {
            Some(install) => format!("Overrides registry v{}", install.version),
            None => "Overrides registry install".to_owned(),
        }),
        ProviderSource::AutoDetected => Some("Overrides detected binary".to_owned()),
        ProviderSource::Manual => Some("Overrides manual definition".to_owned()),
        ProviderSource::Native => None,
    }
}

/// What a new definition by hand under `id` would override, in the words
/// [`shadowed_words`] says it with once it stands: the install or the
/// binary found that offers a Provider by that ID now. None where nothing
/// does, where `id` is no usable one, or where the user defined it by hand
/// already, which [`defined_already`] refuses.
pub fn manual_would_override(inventory: Option<&ProviderInventory>, id: &str) -> Option<String> {
    let id = id.trim();
    if id_refusal(id).is_some() {
        return None;
    }
    let entry = inventory?.entry(&ProviderId::new(id))?;
    if entry.manual.is_some() {
        return None;
    }
    overrides_words(entry, entry.source)
}

/// The badge a Providers list row wears beside its name, the most pressing
/// first: an update the ACP Registry offers, a Provider turned off, then a
/// definition by hand standing over another source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListBadge {
    Update,
    Off,
    Manual,
}

impl ListBadge {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Update => "Update",
            Self::Off => "Off",
            Self::Manual => "Manual",
        }
    }
}

/// The badge `entry`'s row wears, `enabled` saying whether it is on as the
/// surface shows it now. A Provider found and never turned on wears none: its
/// group says so.
pub fn list_badge(entry: &ProviderInventoryEntry, enabled: bool) -> Option<ListBadge> {
    if group_of(entry) == ProviderGroup::Detected {
        return None;
    }
    if entry
        .registry
        .as_ref()
        .is_some_and(|install| install.update_available.is_some())
    {
        Some(ListBadge::Update)
    } else if !enabled {
        Some(ListBadge::Off)
    } else if entry.source == ProviderSource::Manual && !entry.shadowed.is_empty() {
        Some(ListBadge::Manual)
    } else {
        None
    }
}

/// How a Provider stands, as a surface colours it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AvailabilityTone {
    /// Usable for new Sessions.
    Ready,
    /// Usable, with something worth the reader's attention.
    Warning,
    /// Being looked at now.
    Checking,
    /// Unusable until the reader fixes something outside Shaman.
    Unavailable,
    /// Shaman could not tell.
    Failed,
    /// Turned off, so never looked at.
    Off,
}

/// How a Provider's Availability reads: a headline and the lines under it,
/// each plain text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AvailabilityWords {
    pub tone: AvailabilityTone,
    pub headline: String,
    pub detail: Vec<String>,
}

/// How `status` reads to a reader.
pub fn availability_words(status: &ProviderCatalogStatus) -> AvailabilityWords {
    let words = |tone, headline: &str, detail: Vec<&str>| AvailabilityWords {
        tone,
        headline: headline.to_owned(),
        detail: detail
            .into_iter()
            .map(plain_text)
            .filter(|line| !line.is_empty())
            .collect(),
    };
    match status {
        ProviderCatalogStatus::Fresh => {
            words(AvailabilityTone::Ready, "Ready for new sessions", vec![])
        }
        ProviderCatalogStatus::Warning { message } => words(
            AvailabilityTone::Warning,
            "Ready, with a warning",
            vec![message],
        ),
        ProviderCatalogStatus::Refreshing => {
            words(AvailabilityTone::Checking, "Checking availability…", vec![])
        }
        ProviderCatalogStatus::Stale { message } => words(
            AvailabilityTone::Warning,
            "Showing what it last found",
            vec![message],
        ),
        ProviderCatalogStatus::Failed { message } => words(
            AvailabilityTone::Failed,
            "Couldn't check availability",
            vec![message],
        ),
        ProviderCatalogStatus::Unavailable {
            reason,
            message,
            fix,
        } => words(
            AvailabilityTone::Unavailable,
            &sentence_case(reason.label()),
            vec![message, fix],
        ),
        ProviderCatalogStatus::Disabled => words(
            AvailabilityTone::Off,
            "Off, so Shaman leaves it alone",
            vec![],
        ),
        ProviderCatalogStatus::Unknown => words(
            AvailabilityTone::Failed,
            "Stands in a way this Shaman doesn't know",
            vec![],
        ),
    }
}

/// How `entry`'s Availability reads as a surface shows it now: off where it
/// is off as shown (a change of its Enablement may not have reached the
/// inventory yet), being checked while every Provider is, else as the
/// inventory last found it.
pub fn shown_availability(
    entry: &ProviderInventoryEntry,
    enabled: bool,
    rechecking: bool,
) -> AvailabilityWords {
    if !enabled {
        availability_words(&ProviderCatalogStatus::Disabled)
    } else if rechecking {
        availability_words(&ProviderCatalogStatus::Refreshing)
    } else {
        availability_words(&entry.availability)
    }
}

/// `text` with the Markdown backticks a Provider's own words may carry taken
/// out, and its ends trimmed.
pub fn plain_text(text: &str) -> String {
    text.replace('`', "").trim().to_owned()
}

/// What a Server said in refusing a Provider route, as a sentence a reader is
/// shown: plain text, beginning with a capital and ending with a full stop.
pub fn refusal_sentence(message: &str) -> String {
    let plain = sentence_case(&plain_text(message));
    if plain.is_empty() || plain.ends_with(['.', '!', '?']) {
        plain
    } else {
        format!("{plain}.")
    }
}

fn sentence_case(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// Whether `entry` is on as `settings` say now: its Enablement where the
/// Settings pin one, else as its source has it. The Settings are read first
/// since a change of them lands before the inventory is read again.
pub fn enabled_in(entry: &ProviderInventoryEntry, settings: &EffectiveSettings) -> bool {
    match entry.kind {
        ProviderKind::Native => provider_enablement(&entry.id)
            .and_then(|descriptor| descriptor.effective(settings))
            .map_or(entry.enabled, |choice| choice.value == "true"),
        ProviderKind::Acp => settings
            .acp_provider(&entry.id)
            .and_then(|pinned| pinned.enabled)
            .unwrap_or_else(|| entry.source.enabled_by_default()),
        ProviderKind::Unknown => entry.enabled,
    }
}

/// The Config Document key turning `entry` on or off: a Native Provider's
/// schema Enablement key, or an ACP Provider's `provider.<id>.enabled`.
pub fn enablement_key(entry: &ProviderInventoryEntry) -> String {
    match entry.kind {
        ProviderKind::Native => provider_enablement(&entry.id).map_or_else(
            || format!("provider.{}.enabled", entry.id),
            |descriptor| descriptor.key.to_owned(),
        ),
        ProviderKind::Acp | ProviderKind::Unknown => AcpProviderSetting::Enabled.key(&entry.id),
    }
}

/// The change turning `entry` on or off: a Native Provider's Enablement
/// Setting, or an ACP Provider's `enabled` pin. None for a Native Provider
/// this build's schema gives no Enablement, or a kind this build does not
/// know.
pub fn enablement_change(entry: &ProviderInventoryEntry, on: bool) -> Option<SettingMutation> {
    match entry.kind {
        ProviderKind::Native => {
            let descriptor = provider_enablement(&entry.id)?;
            let shaman_protocol::settings::SettingValues::Fixed(choices) = descriptor.values else {
                return None;
            };
            let value = if on { "true" } else { "false" };
            choices
                .iter()
                .find(|choice| choice.value == value)
                .map(|choice| choice.mutation())
        }
        ProviderKind::Acp => Some(SettingMutation::ProviderAcp {
            provider: entry.id.clone(),
            pin: AcpProviderPin::Enabled(Some(on)),
        }),
        ProviderKind::Unknown => None,
    }
}

/// The change taking `entry`'s Enablement pin out so its built-in or source
/// default resumes. None for a Native Provider this build's schema gives no
/// Enablement, or a kind this build does not know.
pub fn enablement_reset(entry: &ProviderInventoryEntry) -> Option<SettingMutation> {
    match entry.kind {
        ProviderKind::Native => Some(provider_enablement(&entry.id)?.reset.clone()),
        ProviderKind::Acp => Some(AcpProviderSetting::Enabled.reset(&entry.id)),
        ProviderKind::Unknown => None,
    }
}

/// Every Config Document key whose diagnostics belong to `entry`: its
/// Enablement key plus every static [`provider_settings`] key for a Native
/// Provider, or every `provider.<id>.*` key of [`AcpProviderSetting::ALL`] for
/// an ACP Provider.
pub fn provider_diagnostic_keys(entry: &ProviderInventoryEntry) -> Vec<String> {
    match entry.kind {
        ProviderKind::Native => {
            let enablement = enablement_key(entry);
            let mut keys = vec![enablement.clone()];
            for descriptor in provider_settings(&entry.id) {
                if descriptor.key != enablement {
                    keys.push(descriptor.key.to_owned());
                }
            }
            keys
        }
        ProviderKind::Acp => AcpProviderSetting::ALL
            .into_iter()
            .map(|setting| setting.key(&entry.id))
            .collect(),
        ProviderKind::Unknown => vec![enablement_key(entry)],
    }
}

/// The change pinning an ACP Provider's Approval Posture to `permissions`.
pub fn acp_permissions_change(
    provider: &ProviderId,
    permissions: AcpPermissions,
) -> SettingMutation {
    SettingMutation::ProviderAcp {
        provider: provider.clone(),
        pin: AcpProviderPin::Permissions(Some(permissions)),
    }
}

/// The change taking an ACP Provider's Approval Posture pin out, so it asks
/// again.
pub fn acp_permissions_reset(provider: &ProviderId) -> SettingMutation {
    SettingMutation::ProviderAcp {
        provider: provider.clone(),
        pin: AcpProviderPin::Permissions(None),
    }
}

/// How a Provider is taken off this machine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemovalKind {
    /// Its ACP Registry install is uninstalled.
    Uninstall,
    /// The user's definition of it by hand is taken out.
    Remove,
}

impl RemovalKind {
    /// The action's label, as its button reads.
    pub const fn action(self) -> &'static str {
        match self {
            Self::Uninstall => "Uninstall",
            Self::Remove => "Remove",
        }
    }

    /// The act, in words following "Couldn't".
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Uninstall => "uninstall",
            Self::Remove => "remove",
        }
    }

    /// The confirmation's title.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Uninstall => "Uninstall provider",
            Self::Remove => "Remove provider",
        }
    }

    /// The action's label while it runs.
    pub const fn running(self) -> &'static str {
        match self {
            Self::Uninstall => "Uninstalling…",
            Self::Remove => "Removing…",
        }
    }
}

/// What taking a Provider off this machine does: how, and what runs in its
/// place afterwards, where anything does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Removal {
    pub kind: RemovalKind,
    /// What it runs from afterwards, in words following "runs it from".
    pub reverts_to: Option<String>,
}

/// The note every removal's confirmation carries.
pub const REMOVAL_KEEPS_SESSIONS: &str = "Past sessions that used it stay readable.";

impl Removal {
    /// What runs in its place once it is removed, where anything does.
    pub fn reverts_note(&self) -> Option<String> {
        self.reverts_to
            .as_ref()
            .map(|reverts_to| format!("Once it's removed, Shaman runs it from {reverts_to}."))
    }

    /// The confirmation's lines under its question.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = vec![REMOVAL_KEEPS_SESSIONS.to_owned()];
        notes.extend(self.reverts_note());
        notes
    }
}

/// How `entry` is taken off this machine, where it can be: a definition by
/// hand is removed and an ACP Registry install uninstalled. A Native
/// Provider, or one Shaman found alone, has nothing to remove.
pub fn removal(entry: &ProviderInventoryEntry) -> Option<Removal> {
    let kind = match entry.source {
        ProviderSource::Manual => RemovalKind::Remove,
        ProviderSource::Registry => RemovalKind::Uninstall,
        ProviderSource::Native | ProviderSource::AutoDetected => return None,
    };
    let reverts_to = entry.shadowed.first().and_then(|next| match next {
        ProviderSource::Registry => Some(match &entry.registry {
            Some(install) => format!("the registry install (v{})", install.version),
            None => "the registry install".to_owned(),
        }),
        ProviderSource::AutoDetected => Some("the binary detected on this machine".to_owned()),
        ProviderSource::Manual | ProviderSource::Native => None,
    });
    Some(Removal { kind, reverts_to })
}

/// How what is installed of a Provider from the ACP Registry was checked: a
/// `binary` archive by its published checksum, where one was, and a package
/// by the toolchain fetching it.
pub fn integrity_words(install: &RegistryInstall) -> &'static str {
    match install.checksum_verified {
        Some(true) => "Checksum verified",
        Some(false) => "Checksum not published",
        None => "Fetched by its toolchain",
    }
}

/// What an update from the ACP Registry did, as the note it leaves: the
/// version it updated to, or that there was nothing newer, with what drained
/// where Sessions were Working on it either way.
pub fn update_words(update: &RegistryUpdate) -> String {
    let done = if update.changed {
        format!("Updated to v{}.", update.install.version)
    } else {
        format!("Already up to date at v{}.", update.install.version)
    };
    match draining_note(update.draining_sessions) {
        Some(draining) => format!("{done} {draining}"),
        None => done,
    }
}

/// What an act on a Provider the Server refused says, `verb` naming the act
/// as it follows "Couldn't" (`install`, `update`, `uninstall`, `remove`,
/// `save`) and `message` saying why, a sentence. A conflict — a Session on the
/// Provider at work, or another act on it under way — is one the reader may
/// ask again once that has settled, and says it couldn't be done now.
pub fn act_failed_words(verb: &str, message: &str, conflict: bool) -> String {
    let now = if conflict { " now" } else { "" };
    format!("Couldn't {verb} it{now}. {message}")
}

/// What a browser says where the ACP Registry could not be read: in place of
/// the list before any was read, or above the one shown, which stays.
pub fn registry_read_failed_words(message: &str, shown_before: bool) -> String {
    if shown_before {
        format!("Couldn't refresh the ACP registry. {message}")
    } else {
        format!("Couldn't read the ACP registry. {message}")
    }
}

/// The action opening the form on the user's definition of a Provider by
/// hand.
pub const EDIT_DEFINITION: &str = "Edit configuration…";

/// The footer's note after a check for updates: none where the ACP Registry
/// answered afresh, and where Shaman could only offer what it read before,
/// that it is offline.
pub fn updates_checked_words(stale: bool) -> Option<&'static str> {
    stale.then_some("Offline: updates are judged by what the ACP registry offered when last read.")
}

/// The summary reported after checking for ACP Provider updates and reading
/// the refreshed inventory: `"Every installed provider is up to date."` or
/// `"Updates available: <Name> v<ver>, …."`, prefixed with
/// [`updates_checked_words`] when `stale` is true.
pub fn updates_check_summary(inventory: Option<&ProviderInventory>, stale: bool) -> String {
    let updates = inventory
        .into_iter()
        .flat_map(|inventory| &inventory.providers)
        .filter_map(|entry| {
            let version = entry.registry.as_ref()?.update_available.as_ref()?;
            Some(format!("{} v{version}", entry.display_name))
        })
        .collect::<Vec<_>>();
    let found = if updates.is_empty() {
        "Every installed provider is up to date.".to_owned()
    } else {
        format!("Updates available: {}.", updates.join(", "))
    };
    match updates_checked_words(stale) {
        Some(offline) => format!("{offline} {found}"),
        None => found,
    }
}

/// The footer's note where a check for updates failed, `message` saying why.
pub fn updates_check_failed_words(message: &str) -> String {
    format!("Couldn't check for updates. {message}")
}

/// The footer's note where re-checking Availability failed.
pub fn recheck_failed_words(message: &str) -> String {
    format!("Couldn't check availability. {message}")
}

/// What the list says where its Providers could not be read: in place of the
/// list before any was read, or beneath the one shown, which stays.
pub fn read_failed_words(message: &str, shown_before: bool) -> String {
    if shown_before {
        format!("Couldn't refresh providers. {message}")
    } else {
        format!("Couldn't read providers. {message}")
    }
}

/// The Settings the Approval Posture of a Native Provider is, in the order
/// a surface lists them, read off the posture the protocol gives it: none
/// for an ACP Provider, whose posture is its `provider.<id>.permissions`.
pub fn approval_posture_settings(provider: &ProviderId) -> Vec<&'static SettingDescriptor> {
    let Some(posture) = ApprovalPosture::for_provider(
        provider,
        Some(ProviderKind::Native),
        &EffectiveSettings::default(),
    ) else {
        return Vec::new();
    };
    let keys: &[&str] = match posture {
        ApprovalPosture::Codex { .. } => &[
            keys::PROVIDER_CODEX_APPROVAL_POLICY,
            keys::PROVIDER_CODEX_SANDBOX_MODE,
        ],
        ApprovalPosture::Claude { .. } => &[keys::PROVIDER_CLAUDE_PERMISSION_MODE],
        ApprovalPosture::Copilot { .. } => &[keys::PROVIDER_COPILOT_PERMISSIONS],
        ApprovalPosture::Acp { .. } | ApprovalPosture::Unknown => &[],
    };
    keys.iter()
        .filter_map(|key| SCHEMA.iter().find(|descriptor| descriptor.key == *key))
        .collect()
}

/// Every other Setting configuring a Native Provider in `schema`, its
/// Enablement and Approval Posture left out: Codex's "Reasoning summary" and
/// any future Fixed or Open Provider Setting declared in `schema`.
pub fn other_provider_settings_in(
    schema: &'static [SettingDescriptor],
    provider: &ProviderId,
) -> Vec<&'static SettingDescriptor> {
    let prefix = format!("provider.{provider}.");
    let enablement = format!("provider.{provider}.enabled");
    let posture = approval_posture_settings(provider);
    schema
        .iter()
        .filter(|descriptor| {
            descriptor.group == SettingGroup::Providers
                && descriptor.key.starts_with(&prefix)
                && descriptor.key != enablement
                && !posture.iter().any(|posture| posture.key == descriptor.key)
        })
        .collect()
}

/// Every other Setting configuring a Native Provider, its Enablement and
/// Approval Posture left out: Codex's "Reasoning summary".
pub fn other_provider_settings(provider: &ProviderId) -> Vec<&'static SettingDescriptor> {
    other_provider_settings_in(SCHEMA, provider)
}

/// The note a change to a running Provider leaves where Sessions were
/// Working on it as it changed: each finishes its Turn on what ran before.
pub fn draining_note(draining_sessions: u32) -> Option<String> {
    match draining_sessions {
        0 => None,
        1 => Some("1 working session finishes its turn on the provider as it was.".to_owned()),
        many => Some(format!(
            "{many} working sessions finish their turn on the provider as it was."
        )),
    }
}

// What follows is beyond what a list of Providers reads: the composition both
// TUI surfaces list, the ACP Registry as a browser reads it, and a definition
// by hand as a form drafts it.

/// Every Provider a list shows, each beside its group, in order: every Native
/// Provider this build's schema gives an Enablement, whether or not an
/// inventory has been heard — so one turned off, or a Server not yet asked,
/// still offers it — then every ACP Provider the inventory tells, the
/// configured before those only detected.
pub fn listed_with_natives(
    inventory: Option<&ProviderInventory>,
) -> Vec<(Cow<'_, ProviderInventoryEntry>, ProviderGroup)> {
    let listed = inventory.map(listed).unwrap_or_default();
    let natives = NATIVE_PROVIDER_IDS
        .iter()
        .filter(|id| provider_enablement(&ProviderId::new(**id)).is_some())
        .map(|id| {
            let told = listed
                .configured
                .iter()
                .find(|entry| entry.id.as_str() == *id);
            let entry = told.map_or_else(
                || Cow::Owned(native_floor_entry(id)),
                |entry| Cow::Borrowed(*entry),
            );
            (entry, ProviderGroup::Configured)
        })
        .collect::<Vec<_>>();
    let acp = listed
        .in_order()
        .filter(|entry| !entry.id.is_native())
        .map(|entry| (Cow::Borrowed(entry), group_of(entry)));
    natives.into_iter().chain(acp).collect()
}

/// A Native Provider as a list shows it where no inventory tells of it: off,
/// as its source has it until the Settings say otherwise, named as Shaman
/// names it, and nothing known of how it stands.
pub fn native_floor_entry(id: &str) -> ProviderInventoryEntry {
    let id = ProviderId::new(id);
    ProviderInventoryEntry {
        display_name: crate::providers::name_without_catalog(&id).to_owned(),
        id,
        kind: ProviderKind::Native,
        source: ProviderSource::Native,
        shadowed: Vec::new(),
        enabled: ProviderSource::Native.enabled_by_default(),
        availability: ProviderCatalogStatus::Disabled,
        launch: None,
        registry: None,
        manual: None,
    }
}

/// The Approval Posture after `now` as a reader cycles them, wrapping past
/// the last; the first for one this build does not know.
pub fn next_acp_permissions(now: AcpPermissions) -> AcpPermissions {
    let place = AcpPermissions::ALL
        .iter()
        .position(|value| *value == now)
        .map_or(0, |place| (place + 1) % AcpPermissions::ALL.len());
    AcpPermissions::ALL[place]
}

/// What a masked `acp.env` value reads as, however long the value is, so the
/// mask tells nothing of it.
pub const MASKED_VALUE: &str = "••••••••";

/// What a read-only surface says starts a Provider: its command and
/// arguments on one line, an argument holding a space quoted.
pub fn launch_line(launch: &AcpLaunchOutline) -> String {
    std::iter::once(launch.command.as_str())
        .chain(launch.args.iter().map(String::as_str))
        .map(|word| {
            if word.is_empty() || word.contains(char::is_whitespace) {
                format!("\"{word}\"")
            } else {
                word.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What a Provider's details say of the variables laid over its environment:
/// their names alone, never a value.
pub fn env_names_line(launch: &AcpLaunchOutline) -> Option<String> {
    (!launch.env.is_empty()).then(|| launch.env.join(", "))
}

/// What a Provider's details say of the archive it was installed from, where
/// its checksum could not be checked.
pub const UNVERIFIED_CHECKSUM: &str = "unverified checksum";

/// Whether an install from the ACP Registry was downloaded with no digest to
/// check it against.
pub fn checksum_unverified(install: &RegistryInstall) -> bool {
    install.checksum_verified == Some(false)
}

/// The ACP Registry's entries a browser lists for `query`, in listing order:
/// those that run on this machine first, then those that do not, each in the
/// order the ACP Registry told them. `query` matches a name, an ID or a
/// description, ignoring case; an empty one matches every entry.
pub fn browse<'a>(catalog: &'a RegistryCatalog, query: &str) -> Vec<&'a RegistryCatalogEntry> {
    let query = query.trim().to_lowercase();
    let matching = catalog
        .entries
        .iter()
        .filter(|entry| query.is_empty() || matches_query(entry, &query));
    let (supported, unsupported): (Vec<_>, Vec<_>) =
        matching.partition(|entry| entry.platform_supported);
    supported.into_iter().chain(unsupported).collect()
}

/// Whether `entry` matches `query`, already lowercased.
fn matches_query(entry: &RegistryCatalogEntry, query: &str) -> bool {
    [
        entry.name.as_str(),
        entry.id.as_str(),
        entry.description.as_str(),
    ]
    .iter()
    .any(|field| field.to_lowercase().contains(query))
}

/// What a browser badges an entry with, where it is installed already.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryBadge {
    Installed,
    UpdateAvailable,
}

impl RegistryBadge {
    /// The badge `entry` wears, where any.
    pub fn of(entry: &RegistryCatalogEntry) -> Option<Self> {
        let installed = entry.installed_version.as_deref()?;
        Some(if installed == entry.version {
            Self::Installed
        } else {
            Self::UpdateAvailable
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Installed => "installed",
            Self::UpdateAvailable => "update available",
        }
    }
}

/// The channel an install or update of `entry` goes through: the one the
/// reader `chosen` where `entry` offers it, else the one it is installed
/// from, which an update keeps to, else its default, else the first it
/// offers.
pub fn registry_channel(
    entry: &RegistryCatalogEntry,
    chosen: Option<AcpChannel>,
    inventory: Option<&ProviderInventory>,
) -> Option<AcpChannel> {
    let offered = |channel: &AcpChannel| entry.available_channels.contains(channel);
    let installed = entry
        .installed_version
        .as_ref()
        .and(inventory)
        .and_then(|inventory| inventory.entry(&entry.id))
        .and_then(|provider| provider.registry.as_ref())
        .map(|install| install.channel);
    chosen
        .filter(offered)
        .or(installed)
        .or(entry.default_channel)
        .or_else(|| entry.available_channels.first().copied())
}

/// Whether installing `entry` through `channel` downloads what Shaman cannot
/// check: a `binary` build the ACP Registry publishes no checksum for. A
/// package a toolchain fetches is that toolchain's to check. What a browser
/// says of it is [`UNVERIFIED_CHECKSUM`], as an install's details say it
/// after.
pub fn download_unverified(entry: &RegistryCatalogEntry, channel: Option<AcpChannel>) -> bool {
    channel == Some(AcpChannel::Binary) && entry.checksum_published == Some(false)
}

/// Why an entry cannot be installed on this machine, as a browser says it.
pub const UNSUPPORTED_PLATFORM: &str = "Not available for this platform";

/// Whether an act on an entry of the ACP Registry installs it afresh or
/// updates the install of it there is already.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryAct {
    Install,
    Update,
}

impl RegistryAct {
    /// The act, in words following "Couldn't".
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
        }
    }

    /// What its button says while it runs.
    pub const fn running(self) -> &'static str {
        match self {
            Self::Install => "Installing…",
            Self::Update => "Updating…",
        }
    }

    /// What asks before what the ACP Registry quarantined is installed.
    pub const fn confirm_title(self) -> &'static str {
        match self {
            Self::Install => "Install it anyway?",
            Self::Update => "Update it anyway?",
        }
    }

    /// What that question says beneath its title.
    pub const fn confirm_words(self) -> &'static str {
        match self {
            Self::Install => {
                "Install it only if you trust this release despite why the ACP registry quarantined it."
            }
            Self::Update => {
                "Update to it only if you trust this release despite why the ACP registry quarantined it."
            }
        }
    }

    /// What answers that question yes.
    pub const fn confirm_action(self) -> &'static str {
        match self {
            Self::Install => "Install anyway",
            Self::Update => "Update anyway",
        }
    }

    /// The channel it goes through, as the Server is asked for it: an install
    /// through [`registry_channel`], and an update through the channel the
    /// reader `chosen` where `entry` offers it, else none, which keeps to the
    /// channel installed from.
    pub fn channel(
        self,
        entry: &RegistryCatalogEntry,
        chosen: Option<AcpChannel>,
        inventory: Option<&ProviderInventory>,
    ) -> Option<AcpChannel> {
        match self {
            Self::Install => registry_channel(entry, chosen, inventory),
            Self::Update => chosen.filter(|channel| entry.available_channels.contains(channel)),
        }
    }
}

/// What the reader confirming a quarantined install is told, in a line: why
/// the ACP Registry quarantined it, and that `press` asking again confirms.
pub fn quarantine_question(act: RegistryAct, reason: &str, press: &str) -> String {
    format!(
        "Quarantined: {}. {press} again to {}.",
        plain_text(reason).trim_end_matches('.'),
        act.confirm_action().to_lowercase()
    )
}

/// What an entry of the ACP Registry offers the reader now, which its row,
/// its details and what installing it asks all read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryEntryState {
    /// An install or update of it is under way.
    Running(RegistryAct),
    /// No build of it runs on this machine.
    Unsupported,
    /// Installed at the version offered.
    UpToDate,
    /// Quarantined, its install or update waiting on the reader's word.
    Armed(RegistryAct),
    /// Installed afresh, or updated, at the reader's press.
    Offered(RegistryAct),
}

impl RegistryEntryState {
    /// How `entry` stands, `running` naming the act on it under way and
    /// `armed` whether the reader asked once to install it while quarantined.
    pub fn of(entry: &RegistryCatalogEntry, running: Option<RegistryAct>, armed: bool) -> Self {
        if let Some(act) = running {
            return Self::Running(act);
        }
        if !entry.platform_supported {
            return Self::Unsupported;
        }
        let act = match RegistryBadge::of(entry) {
            Some(RegistryBadge::Installed) => return Self::UpToDate,
            Some(RegistryBadge::UpdateAvailable) => RegistryAct::Update,
            None => RegistryAct::Install,
        };
        if entry.quarantine_reason.is_some() && armed {
            Self::Armed(act)
        } else {
            Self::Offered(act)
        }
    }

    /// Whether the reader may still choose the channel it goes through.
    pub fn chooses_channel(self) -> bool {
        matches!(self, Self::Armed(_) | Self::Offered(_))
    }

    /// What pressing to install `entry`, standing so, asks: the reader's word
    /// first where it is quarantined and not yet given, the act through the
    /// channel it goes through, or nothing where there is nothing to do.
    pub fn press(
        self,
        entry: &RegistryCatalogEntry,
        chosen: Option<AcpChannel>,
        inventory: Option<&ProviderInventory>,
    ) -> RegistryPress {
        match self {
            Self::Offered(_) if entry.quarantine_reason.is_some() => RegistryPress::Arm,
            Self::Offered(act) | Self::Armed(act) => RegistryPress::Ask {
                act,
                channel: act.channel(entry, chosen, inventory),
            },
            Self::Running(_) | Self::Unsupported | Self::UpToDate => RegistryPress::Nothing,
        }
    }
}

/// What pressing to install an entry of the ACP Registry asks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegistryPress {
    /// Ask the reader first: the ACP Registry quarantined it.
    Arm,
    /// Ask the Server for `act` through `channel`, none keeping to the one it
    /// would take.
    Ask {
        act: RegistryAct,
        channel: Option<AcpChannel>,
    },
    Nothing,
}

/// Why the ACP Registry quarantined what updating `provider` installs, where
/// `catalog` says it has.
pub fn update_quarantine<'a>(
    catalog: &'a RegistryCatalog,
    provider: &ProviderId,
) -> Option<&'a str> {
    catalog
        .entries
        .iter()
        .find(|entry| entry.id == *provider)?
        .quarantine_reason
        .as_deref()
}

/// The version of an update `entry`, installed from the ACP Registry, is
/// offered, where it is offered one.
pub fn offered_update(entry: &ProviderInventoryEntry) -> Option<&str> {
    entry.registry.as_ref()?.update_available.as_deref()
}

/// The updates of installed Providers a reader asks from a Provider's
/// details, `R` being what a Client knows a request's answer by. Updating
/// installs what the ACP Registry offers now, which it may have quarantined,
/// and the details hold no catalog saying so; so each press first reads the
/// catalog as the Server read it lately, then updates at once where nothing
/// stands in the way, and asks the reader's word first where the ACP Registry
/// quarantined what it installs or could not be reached to say, as the ACP
/// Registry browser asks before it installs. A question is the reader's about
/// one version: it stands only while the Provider is still offered that one.
#[derive(Clone, Debug)]
pub struct DetailsUpdates<R> {
    updates: Vec<(ProviderId, UpdateStage<R>)>,
}

impl<R> Default for DetailsUpdates<R> {
    fn default() -> Self {
        Self {
            updates: Vec::new(),
        }
    }
}

/// Where one update asked from a Provider's details stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateStage<R> {
    /// Reading the catalog under `request`, for an update to `version`.
    Reading { request: R, version: String },
    /// Waiting on the reader's word.
    Asking(UpdateQuestion),
    /// Updating under this request.
    Updating(R),
}

/// What asks the reader before an update from a Provider's details goes
/// ahead: the version offered, why the ACP Registry quarantined it where it
/// did, and whether the catalog it was judged by is only what was read when
/// the ACP Registry was last reached.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateQuestion {
    pub version: String,
    pub quarantine: Option<String>,
    pub offline: bool,
}

impl UpdateQuestion {
    /// Why it asks, a sentence each: that it is offline, then why the ACP
    /// Registry quarantined the version.
    pub fn reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.offline {
            reasons.push(format!(
                "Offline: whether v{} is quarantined is judged by what the ACP registry said when \
                 last read.",
                self.version
            ));
        }
        if let Some(reason) = &self.quarantine {
            reasons.push(format!(
                "The ACP registry quarantined v{}: {}",
                self.version,
                refusal_sentence(reason)
            ));
        }
        reasons
    }

    /// What it counsels before the reader answers.
    pub fn advice(&self) -> &'static str {
        if self.quarantine.is_some() {
            RegistryAct::Update.confirm_words()
        } else {
            "Update to it only if you trust this release."
        }
    }

    /// The question in a line, `again` saying how the reader gives their
    /// word, as "Press Enter again".
    pub fn sentence(&self, again: &str) -> String {
        format!(
            "{} {again} to {}.",
            self.reasons().join(" "),
            RegistryAct::Update.confirm_action().to_lowercase()
        )
    }
}

/// What pressing to update, or a catalog read for it landing, asks of the
/// Client.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateStep<R> {
    /// Read the ACP Registry's catalog, as the Server read it lately, under
    /// this request.
    ReadCatalog(R),
    /// Update the Provider under this request, through the channel it is
    /// installed from.
    Update(R),
    /// Something stands in the way: the reader is asked.
    Asking,
    /// The catalog could not be read, so nothing is updated: what to say.
    Failed(String),
    Nothing,
}

impl<R: Copy + Eq> DetailsUpdates<R> {
    fn stage(&self, provider: &ProviderId) -> Option<&UpdateStage<R>> {
        self.updates
            .iter()
            .find(|(asked, _)| asked == provider)
            .map(|(_, stage)| stage)
    }

    /// Whether the update of `provider` is under way, its catalog being read
    /// or the update itself running.
    pub fn is_running(&self, provider: &ProviderId) -> bool {
        matches!(
            self.stage(provider),
            Some(UpdateStage::Reading { .. } | UpdateStage::Updating(_))
        )
    }

    /// Whether any update is under way.
    pub fn any_running(&self) -> bool {
        self.updates
            .iter()
            .any(|(_, stage)| !matches!(stage, UpdateStage::Asking(_)))
    }

    /// What the reader is being asked before `entry` is updated, where they
    /// are and it is still offered the version asked about.
    pub fn question(&self, entry: &ProviderInventoryEntry) -> Option<&UpdateQuestion> {
        match self.stage(&entry.id)? {
            UpdateStage::Asking(question)
                if offered_update(entry) == Some(question.version.as_str()) =>
            {
                Some(question)
            }
            _ => None,
        }
    }

    /// The reader pressed to update `entry`: where they are being asked about
    /// the version it is offered, that is their word and it updates under
    /// `request`; where it is under way already, or offered no update,
    /// nothing; else the catalog is read first under `request`.
    pub fn press(&mut self, entry: &ProviderInventoryEntry, request: R) -> UpdateStep<R> {
        let Some(version) = offered_update(entry) else {
            return UpdateStep::Nothing;
        };
        if self.is_running(&entry.id) {
            return UpdateStep::Nothing;
        }
        if self.question(entry).is_some() {
            self.set(&entry.id, UpdateStage::Updating(request));
            return UpdateStep::Update(request);
        }
        self.set(
            &entry.id,
            UpdateStage::Reading {
                request,
                version: version.to_owned(),
            },
        );
        UpdateStep::ReadCatalog(request)
    }

    /// Takes back the question `provider`'s update asks.
    pub fn cancel(&mut self, provider: &ProviderId) {
        self.updates
            .retain(|(asked, stage)| asked != provider || !matches!(stage, UpdateStage::Asking(_)));
    }

    /// Takes back every question asked, as the reader turns elsewhere.
    pub fn cancel_all(&mut self) {
        self.updates
            .retain(|(_, stage)| !matches!(stage, UpdateStage::Asking(_)));
    }

    /// Takes back every question about a version `inventory` no longer
    /// offers: the update withdrawn, or another offered in its place.
    pub fn forget_withdrawn(&mut self, inventory: &ProviderInventory) {
        self.updates.retain(|(provider, stage)| match stage {
            UpdateStage::Asking(question) => inventory
                .entry(provider)
                .and_then(offered_update)
                .is_some_and(|offered| offered == question.version),
            UpdateStage::Reading { .. } | UpdateStage::Updating(_) => true,
        });
    }

    /// Asks the reader `question` about `provider`'s update, as a catalog
    /// landing would: for a scene picturing it.
    pub fn ask(&mut self, provider: &ProviderId, question: UpdateQuestion) {
        self.set(provider, UpdateStage::Asking(question));
    }

    /// Forgets every update, as nothing asked will answer.
    pub fn clear(&mut self) {
        self.updates.clear();
    }

    /// Takes the catalog the read `read` came to, where it was read for an
    /// update, `Err` saying why it could not be: answers the Provider it was
    /// read for beside what to do next — the update under `request` where
    /// nothing stands in the way — and none where it was not one of these.
    pub fn take_catalog(
        &mut self,
        read: R,
        result: Result<&RegistryCatalog, &str>,
        request: R,
    ) -> Option<(ProviderId, UpdateStep<R>)> {
        let (provider, version) =
            self.updates
                .iter()
                .find_map(|(provider, stage)| match stage {
                    UpdateStage::Reading { request, version } if *request == read => {
                        Some((provider.clone(), version.clone()))
                    }
                    _ => None,
                })?;
        let step = match result {
            Ok(catalog) => {
                let quarantine = update_quarantine(catalog, &provider).map(str::to_owned);
                if quarantine.is_some() || catalog.stale {
                    let question = UpdateQuestion {
                        version,
                        quarantine,
                        offline: catalog.stale,
                    };
                    self.set(&provider, UpdateStage::Asking(question));
                    UpdateStep::Asking
                } else {
                    self.set(&provider, UpdateStage::Updating(request));
                    UpdateStep::Update(request)
                }
            }
            Err(message) => {
                self.updates.retain(|(asked, _)| *asked != provider);
                UpdateStep::Failed(act_failed_words(RegistryAct::Update.verb(), message, false))
            }
        };
        Some((provider, step))
    }

    /// Takes the answer to the update `request`, answering the Provider it
    /// updated, where it was one of these.
    pub fn settle(&mut self, request: R) -> Option<ProviderId> {
        let place = self
            .updates
            .iter()
            .position(|(_, stage)| *stage == UpdateStage::Updating(request))?;
        Some(self.updates.remove(place).0)
    }

    fn set(&mut self, provider: &ProviderId, stage: UpdateStage<R>) {
        self.updates.retain(|(asked, _)| asked != provider);
        self.updates.push((provider.clone(), stage));
    }
}

/// The channel after `current` among those `entry` offers, wrapping past the
/// last, or its default where `current` is none it offers.
pub fn next_channel(
    entry: &RegistryCatalogEntry,
    current: Option<AcpChannel>,
) -> Option<AcpChannel> {
    let channels = &entry.available_channels;
    let place = current.and_then(|current| channels.iter().position(|channel| *channel == current));
    match place {
        Some(place) => channels.get((place + 1) % channels.len()).copied(),
        None => entry.default_channel.or_else(|| channels.first().copied()),
    }
}

/// How long ago the ACP Registry was read, as an offline banner says it.
pub fn read_ago(fetched_at_millis: u64, now_millis: u64) -> String {
    let minutes = now_millis.saturating_sub(fetched_at_millis) / 60_000;
    let (count, unit) = match minutes {
        0 => return "just now".to_owned(),
        1..=59 => (minutes, "minute"),
        60..=1439 => (minutes / 60, "hour"),
        _ => (minutes / 1440, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

/// One part of a definition by hand, as a form lays it out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManualField {
    Id,
    DisplayName,
    Command,
    Arguments,
    Environment,
}

impl ManualField {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Id => "ID",
            Self::DisplayName => "Display name",
            Self::Command => "Command",
            Self::Arguments => "Arguments",
            Self::Environment => "Environment",
        }
    }
}

/// Why a draft makes no definition: the field it falls down on, the row of
/// a list field where it is one, and what is wrong, as a form says it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManualDraftRefusal {
    pub field: ManualField,
    /// The row of [`ManualField::Arguments`] or [`ManualField::Environment`]
    /// at fault, counted from zero among the rows the draft holds.
    pub row: Option<usize>,
    pub message: String,
}

/// A definition by hand as a form edits it: every field as typed, the
/// arguments one to a row, and the environment one `KEY=VALUE` to a row. A
/// row left empty is no entry at all. Its `Debug` tells the environment by
/// its names alone (ADR-0043).
#[derive(Clone, Default, Eq, PartialEq)]
pub struct ManualDraft {
    pub id: String,
    pub display_name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
}

impl fmt::Debug for ManualDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManualDraft")
            .field("id", &self.id)
            .field("display_name", &self.display_name)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &env_row_names(&self.env))
            .finish()
    }
}

/// The names `rows`, each one `KEY=VALUE`, set, a row with no `=` yet all
/// name: what may be told of an environment where its values may not.
pub fn env_row_names(rows: &[String]) -> Vec<&str> {
    rows.iter()
        .map(|row| row.split_once('=').map_or(row.as_str(), |(name, _)| name))
        .collect()
}

impl ManualDraft {
    /// The draft editing the user's definition of `id`.
    pub fn editing(id: &ProviderId, definition: &ManualAcpProvider) -> Self {
        Self {
            id: id.as_str().to_owned(),
            display_name: definition.display_name.clone().unwrap_or_default(),
            command: definition.acp.command.clone(),
            args: definition.acp.args.clone(),
            env: definition
                .acp
                .env
                .variables()
                .map(|(name, value)| format!("{name}={value}"))
                .collect(),
        }
    }

    /// The Provider and definition this draft makes, or why it makes none.
    /// The ID is judged as an ACP Provider's, and the launch by the rules the
    /// Server holds a definition to, so a draft this accepts is refused by
    /// the Server only for what this machine alone can tell. Its environment
    /// is its rows, each `KEY=VALUE`.
    pub fn definition(&self) -> Result<(ProviderId, ManualAcpProvider), ManualDraftRefusal> {
        let mut env = Vec::with_capacity(self.env.len());
        for (row, entry) in self.env.iter().enumerate() {
            if entry.is_empty() {
                env.push(("", ""));
                continue;
            }
            let Some(variable) = entry.split_once('=') else {
                return Err(ManualDraftRefusal {
                    field: ManualField::Environment,
                    row: Some(row),
                    message: "Write each variable as KEY=VALUE".to_owned(),
                });
            };
            env.push(variable);
        }
        self.definition_with_env(&env)
    }

    /// [`Self::definition`] for a form holding each variable's name and value
    /// apart: `env` is its rows, one `(name, value)` to a row, a row with
    /// neither no variable at all. `self.env` is not read.
    pub fn definition_with_env(
        &self,
        env: &[(&str, &str)],
    ) -> Result<(ProviderId, ManualAcpProvider), ManualDraftRefusal> {
        let refuse = |field, row, message: String| ManualDraftRefusal {
            field,
            row,
            message,
        };
        let id = self.id.trim();
        if let Some(refusal) = id_refusal(id) {
            return Err(refuse(ManualField::Id, None, refusal));
        }
        let args = rows_of(&self.args);
        let mut variables = std::collections::BTreeMap::new();
        for (row, (name, value)) in env.iter().enumerate() {
            if name.is_empty() && value.is_empty() {
                continue;
            }
            if name.is_empty() {
                return Err(refuse(
                    ManualField::Environment,
                    Some(row),
                    "Name this variable".to_owned(),
                ));
            }
            if variables
                .insert((*name).to_owned(), (*value).to_owned())
                .is_some()
            {
                return Err(refuse(
                    ManualField::Environment,
                    Some(row),
                    format!("{name} is set twice"),
                ));
            }
        }
        let acp = AcpLaunch {
            command: self.command.trim().to_owned(),
            args: args.iter().map(|(_, arg)| (*arg).to_owned()).collect(),
            env: AcpEnv::new(variables),
        };
        if let Some(refusal) = acp.refusal() {
            use shaman_protocol::AcpLaunchRefusal as Refusal;
            let env_row = |name: Option<&str>| {
                name.and_then(|name| env.iter().position(|(row_name, _)| *row_name == name))
            };
            let (field, row) = match &refusal {
                Refusal::EmptyCommand | Refusal::CommandBreaksALine | Refusal::RelativeCommand => {
                    (ManualField::Command, None)
                }
                Refusal::ArgumentBreaksALine { place } => (
                    ManualField::Arguments,
                    args.get(place - 1).map(|(row, _)| *row),
                ),
                Refusal::EmptyEnvName { place } | Refusal::EnvNameMalformed { place } => (
                    ManualField::Environment,
                    env_row(acp.env.names().nth(place.saturating_sub(1))),
                ),
                Refusal::EnvValueHoldsNul { name } => {
                    (ManualField::Environment, env_row(Some(name)))
                }
            };
            return Err(refuse(field, row, format!("Not usable: {refusal}")));
        }
        let display_name = self.display_name.trim();
        Ok((
            ProviderId::new(id),
            ManualAcpProvider {
                display_name: (!display_name.is_empty()).then(|| display_name.to_owned()),
                acp,
            },
        ))
    }
}

/// The rows of a list field that hold an entry, each beside the row it is.
fn rows_of(rows: &[String]) -> Vec<(usize, &str)> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| !row.is_empty())
        .map(|(row, entry)| (row, entry.as_str()))
        .collect()
}

/// Why `id` is no ID an ACP Provider may take, as a form says it beneath
/// its ID: the words [`ManualDraft::definition`] refuses it with.
pub fn id_refusal(id: &str) -> Option<String> {
    ProviderId::acp_refusal(id.trim()).map(|refusal| format!("Not a usable ID: {refusal}"))
}

/// Why a new definition by hand may not be saved under `provider`: the user
/// defined it by hand already, and saving would overwrite that one unseen.
/// None where `editing` names the definition being edited, which a save
/// rewrites as meant.
pub fn defined_already(
    inventory: Option<&ProviderInventory>,
    editing: Option<&ProviderId>,
    provider: &ProviderId,
) -> Option<ManualDraftRefusal> {
    if editing.is_some() {
        return None;
    }
    inventory?.entry(provider)?.manual.as_ref()?;
    Some(ManualDraftRefusal {
        field: ManualField::Id,
        row: None,
        message: format!(
            "You defined {provider} by hand already. Edit it from its details instead."
        ),
    })
}

/// An environment row as a form shows it while values are masked: its name
/// and the mask in place of its value. A row with no `=` yet is all name.
pub fn masked_env_row(row: &str) -> String {
    match row.split_once('=') {
        Some((name, _)) => format!("{name}={MASKED_VALUE}"),
        None => row.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{AcpChannel, AcpLaunchOutline, ProviderUnavailability, RegistryInstall};

    use super::*;

    fn entry(id: &str, kind: ProviderKind, source: ProviderSource) -> ProviderInventoryEntry {
        ProviderInventoryEntry {
            id: ProviderId::new(id),
            display_name: id.to_owned(),
            kind,
            source,
            shadowed: Vec::new(),
            enabled: source.enabled_by_default(),
            availability: ProviderCatalogStatus::Fresh,
            launch: (kind == ProviderKind::Acp).then(|| AcpLaunchOutline {
                command: id.to_owned(),
                args: vec!["acp".to_owned()],
                env: vec!["TOKEN".to_owned()],
            }),
            registry: None,
            manual: None,
        }
    }

    fn install(version: &str, update: Option<&str>) -> RegistryInstall {
        RegistryInstall {
            id: ProviderId::new("opencode"),
            name: "OpenCode".to_owned(),
            version: version.to_owned(),
            channel: AcpChannel::Npx,
            checksum_verified: None,
            update_available: update.map(str::to_owned),
        }
    }

    fn native(id: &str) -> ProviderInventoryEntry {
        entry(id, ProviderKind::Native, ProviderSource::Native)
    }

    fn acp(id: &str, source: ProviderSource) -> ProviderInventoryEntry {
        entry(id, ProviderKind::Acp, source)
    }

    #[test]
    fn a_list_puts_native_providers_first_in_fixed_order_then_acp_by_id_and_detected_apart() {
        let mut turned_on = acp("goose", ProviderSource::AutoDetected);
        turned_on.enabled = true;
        let inventory = ProviderInventory {
            providers: vec![
                acp("zed", ProviderSource::Manual),
                native("claude"),
                acp("gemini", ProviderSource::AutoDetected),
                turned_on,
                native("codex"),
                acp("opencode", ProviderSource::Registry),
                native("copilot"),
            ],
        };
        let listed = listed(&inventory);
        let ids = |entries: &[&ProviderInventoryEntry]| {
            entries
                .iter()
                .map(|entry| entry.id.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(&listed.configured),
            ["codex", "copilot", "claude", "goose", "opencode", "zed"]
        );
        assert_eq!(ids(&listed.detected), ["gemini"]);
        assert_eq!(listed.in_order().count(), 7);
    }

    #[test]
    fn a_source_and_what_it_overrides_read_as_the_spec_words_them() {
        let mut registry = acp("opencode", ProviderSource::Registry);
        registry.registry = Some(install("1.2.0", None));
        assert_eq!(source_words(&registry), "Registry v1.2.0 · npx");
        assert_eq!(source_words(&native("codex")), "Native");
        assert_eq!(
            source_words(&acp("goose", ProviderSource::AutoDetected)),
            "Detected"
        );

        let mut manual = acp("opencode", ProviderSource::Manual);
        manual.registry = Some(install("1.2.0", None));
        manual.shadowed = vec![ProviderSource::Registry, ProviderSource::AutoDetected];
        assert_eq!(source_words(&manual), "Manual");
        assert_eq!(
            shadowed_words(&manual),
            ["Overrides registry v1.2.0", "Overrides detected binary"]
        );
    }

    #[test]
    fn a_row_wears_update_before_off_before_manual_and_a_detected_one_wears_none() {
        let mut manual = acp("opencode", ProviderSource::Manual);
        manual.shadowed = vec![ProviderSource::AutoDetected];
        assert_eq!(list_badge(&manual, true), Some(ListBadge::Manual));
        assert_eq!(list_badge(&manual, false), Some(ListBadge::Off));
        manual.registry = Some(install("1.2.0", Some("1.3.0")));
        assert_eq!(list_badge(&manual, false), Some(ListBadge::Update));
        assert_eq!(list_badge(&native("codex"), true), None);
        assert_eq!(
            list_badge(&acp("gemini", ProviderSource::AutoDetected), false),
            None
        );
    }

    #[test]
    fn availability_reads_as_plain_text_without_backticks() {
        let words = availability_words(&ProviderCatalogStatus::Unavailable {
            reason: ProviderUnavailability::NotSignedIn,
            message: "Copilot is not signed in".to_owned(),
            fix: "Run `copilot login`, then re-check".to_owned(),
        });
        assert_eq!(words.tone, AvailabilityTone::Unavailable);
        assert_eq!(words.headline, "Not signed in");
        assert_eq!(
            words.detail,
            [
                "Copilot is not signed in",
                "Run copilot login, then re-check"
            ]
        );
        assert_eq!(
            availability_words(&ProviderCatalogStatus::Disabled).tone,
            AvailabilityTone::Off
        );
        assert!(
            availability_words(&ProviderCatalogStatus::Fresh)
                .detail
                .is_empty()
        );
    }

    #[test]
    fn a_native_providers_posture_is_the_settings_its_approval_posture_names() {
        let keys = |id: &str| {
            approval_posture_settings(&ProviderId::new(id))
                .into_iter()
                .map(|descriptor| descriptor.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys("codex"),
            [
                "provider.codex.approvalPolicy",
                "provider.codex.sandboxMode"
            ]
        );
        assert_eq!(keys("claude"), ["provider.claude.permissionMode"]);
        assert_eq!(keys("copilot"), ["provider.copilot.permissions"]);
        assert!(keys("gemini").is_empty());
        assert_eq!(
            other_provider_settings(&ProviderId::new("codex"))
                .into_iter()
                .map(|descriptor| descriptor.key)
                .collect::<Vec<_>>(),
            ["provider.codex.reasoningSummary"]
        );
    }

    #[test]
    fn availability_shows_off_and_checking_over_what_was_last_found() {
        let mut copilot = native("copilot");
        copilot.availability = ProviderCatalogStatus::Failed {
            message: "boom".to_owned(),
        };
        assert_eq!(
            shown_availability(&copilot, false, true).tone,
            AvailabilityTone::Off
        );
        assert_eq!(
            shown_availability(&copilot, true, true).tone,
            AvailabilityTone::Checking
        );
        assert_eq!(
            shown_availability(&copilot, true, false).tone,
            AvailabilityTone::Failed
        );
    }

    #[test]
    fn an_update_says_whether_it_changed_anything_and_what_drains() {
        let update = |changed, draining_sessions| RegistryUpdate {
            install: install("1.5.0", None),
            changed,
            draining_sessions,
        };
        assert_eq!(update_words(&update(true, 0)), "Updated to v1.5.0.");
        assert_eq!(
            update_words(&update(true, 1)),
            "Updated to v1.5.0. 1 working session finishes its turn on the provider as it was."
        );
        assert_eq!(
            update_words(&update(false, 0)),
            "Already up to date at v1.5.0."
        );
        assert_eq!(
            integrity_words(&install("1.5.0", None)),
            "Fetched by its toolchain"
        );
        assert!(updates_checked_words(false).is_none());
        assert!(updates_checked_words(true).is_some());
    }

    #[test]
    fn a_refusal_reads_as_a_sentence() {
        assert_eq!(
            refusal_sentence(
                "a session of `opencode` is working; uninstall it once that has finished"
            ),
            "A session of opencode is working; uninstall it once that has finished."
        );
        assert_eq!(
            refusal_sentence("Nothing is installed."),
            "Nothing is installed."
        );
    }

    #[test]
    fn enablement_reads_the_settings_pin_first_and_changes_through_the_right_setting() {
        let mut settings = EffectiveSettings::default();
        let gemini = acp("gemini", ProviderSource::AutoDetected);
        assert!(!enabled_in(&gemini, &settings), "found alone, it is off");
        settings.provider.acp.insert(
            gemini.id.clone(),
            shaman_protocol::AcpProviderSettings {
                enabled: Some(true),
                ..Default::default()
            },
        );
        assert!(enabled_in(&gemini, &settings), "the pin turns it on");
        assert_eq!(
            enablement_change(&gemini, true),
            Some(SettingMutation::ProviderAcp {
                provider: gemini.id.clone(),
                pin: AcpProviderPin::Enabled(Some(true)),
            })
        );

        let codex = native("codex");
        assert!(!enabled_in(&codex, &settings));
        settings.provider.codex.enabled = true;
        assert!(enabled_in(&codex, &settings));
        assert_eq!(
            enablement_change(&codex, false),
            Some(SettingMutation::ProviderCodexEnabled { value: Some(false) })
        );
    }

    #[test]
    fn removal_uninstalls_a_registry_install_removes_a_manual_one_and_says_what_takes_over() {
        assert_eq!(removal(&native("codex")), None);
        assert_eq!(removal(&acp("gemini", ProviderSource::AutoDetected)), None);

        let registry = removal(&acp("opencode", ProviderSource::Registry)).unwrap();
        assert_eq!(registry.kind, RemovalKind::Uninstall);
        assert_eq!(registry.notes(), [REMOVAL_KEEPS_SESSIONS]);

        let mut manual = acp("opencode", ProviderSource::Manual);
        manual.registry = Some(install("1.2.0", None));
        manual.shadowed = vec![ProviderSource::Registry];
        let removal = removal(&manual).unwrap();
        assert_eq!(removal.kind, RemovalKind::Remove);
        assert_eq!(
            removal.notes(),
            [
                REMOVAL_KEEPS_SESSIONS.to_owned(),
                "Once it's removed, Shaman runs it from the registry install (v1.2.0).".to_owned()
            ]
        );
    }

    #[test]
    fn a_draining_note_counts_the_working_sessions_and_is_absent_for_none() {
        assert_eq!(draining_note(0), None);
        assert_eq!(
            draining_note(1).as_deref(),
            Some("1 working session finishes its turn on the provider as it was.")
        );
        assert_eq!(
            draining_note(3).as_deref(),
            Some("3 working sessions finish their turn on the provider as it was.")
        );
    }

    fn catalog_entry(id: &str, supported: bool) -> RegistryCatalogEntry {
        RegistryCatalogEntry {
            id: ProviderId::new(id),
            name: format!("{id} agent"),
            version: "1.0.0".to_owned(),
            description: format!("The {id} ACP adapter"),
            website: None,
            repository: None,
            available_channels: if supported {
                vec![AcpChannel::Binary, AcpChannel::Npx]
            } else {
                Vec::new()
            },
            default_channel: supported.then_some(AcpChannel::Binary),
            platform_supported: supported,
            quarantine_reason: None,
            installed_version: None,
            checksum_published: None,
        }
    }

    #[test]
    fn a_launch_names_its_env_by_names_alone_and_quotes_a_spaced_argument() {
        let launch = AcpLaunchOutline {
            command: "agy".to_owned(),
            args: vec!["acp".to_owned(), "two words".to_owned()],
            env: vec!["TOKEN".to_owned(), "REGION".to_owned()],
        };
        assert_eq!(launch_line(&launch), "agy acp \"two words\"");
        assert_eq!(env_names_line(&launch).as_deref(), Some("TOKEN, REGION"));
    }

    #[test]
    fn a_browser_lists_what_runs_here_first_and_searches_name_id_and_description() {
        let catalog = RegistryCatalog {
            entries: vec![
                catalog_entry("alpha", false),
                catalog_entry("beta", true),
                catalog_entry("gamma", true),
            ],
            stale: false,
            fetched_at_millis: 0,
        };
        let ids = |entries: Vec<&RegistryCatalogEntry>| {
            entries
                .into_iter()
                .map(|entry| entry.id.as_str().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(browse(&catalog, "")), ["beta", "gamma", "alpha"]);
        assert_eq!(ids(browse(&catalog, "GAMMA")), ["gamma"]);
        assert_eq!(ids(browse(&catalog, "adapter")).len(), 3);
        assert!(browse(&catalog, "nothing like it").is_empty());
    }

    #[test]
    fn an_installed_entry_wears_a_badge_and_channels_cycle_from_the_default() {
        let mut entry = catalog_entry("beta", true);
        assert_eq!(RegistryBadge::of(&entry), None);
        entry.installed_version = Some("1.0.0".to_owned());
        assert_eq!(RegistryBadge::of(&entry), Some(RegistryBadge::Installed));
        entry.installed_version = Some("0.9.0".to_owned());
        assert_eq!(
            RegistryBadge::of(&entry),
            Some(RegistryBadge::UpdateAvailable)
        );

        assert_eq!(next_channel(&entry, None), Some(AcpChannel::Binary));
        assert_eq!(
            next_channel(&entry, Some(AcpChannel::Binary)),
            Some(AcpChannel::Npx)
        );
        assert_eq!(
            next_channel(&entry, Some(AcpChannel::Npx)),
            Some(AcpChannel::Binary)
        );
    }

    #[test]
    fn how_long_ago_the_registry_was_read() {
        assert_eq!(read_ago(0, 30_000), "just now");
        assert_eq!(read_ago(0, 60_000), "1 minute ago");
        assert_eq!(read_ago(0, 3 * 3_600_000), "3 hours ago");
        assert_eq!(read_ago(0, 2 * 86_400_000), "2 days ago");
    }

    #[test]
    fn a_draft_makes_a_definition_dropping_empty_rows_and_naming_the_field_at_fault() {
        let draft = ManualDraft {
            id: "my-acp".to_owned(),
            display_name: " ".to_owned(),
            command: "my-acp".to_owned(),
            args: vec!["--acp".to_owned(), String::new()],
            env: vec!["TOKEN=a=b".to_owned(), String::new()],
        };
        let (id, definition) = draft.definition().unwrap();
        assert_eq!(id.as_str(), "my-acp");
        assert_eq!(definition.display_name, None);
        assert_eq!(definition.acp.args, ["--acp"]);
        assert_eq!(
            definition.acp.env.variables().collect::<Vec<_>>(),
            [("TOKEN", "a=b")]
        );
        assert_eq!(ManualDraft::editing(&id, &definition).env, ["TOKEN=a=b"]);

        let field = |draft: ManualDraft| draft.definition().unwrap_err();
        assert_eq!(
            field(ManualDraft {
                id: "Codex".to_owned(),
                ..draft.clone()
            })
            .field,
            ManualField::Id
        );
        assert_eq!(
            field(ManualDraft {
                id: "codex".to_owned(),
                ..draft.clone()
            })
            .field,
            ManualField::Id
        );
        assert_eq!(
            field(ManualDraft {
                command: "./my-acp".to_owned(),
                ..draft.clone()
            })
            .field,
            ManualField::Command
        );
        let refusal = field(ManualDraft {
            env: vec![String::new(), "TOKEN".to_owned()],
            ..draft.clone()
        });
        assert_eq!(
            (refusal.field, refusal.row),
            (ManualField::Environment, Some(1))
        );
        let refusal = field(ManualDraft {
            args: vec![String::new(), "a\nb".to_owned()],
            ..draft
        });
        assert_eq!(
            (refusal.field, refusal.row),
            (ManualField::Arguments, Some(1))
        );
    }

    #[test]
    fn a_masked_row_keeps_its_name_and_hides_its_value_whatever_its_length() {
        assert_eq!(masked_env_row("TOKEN=x"), "TOKEN=••••••••");
        assert_eq!(
            masked_env_row("TOKEN=a-much-longer-secret"),
            "TOKEN=••••••••"
        );
        assert_eq!(masked_env_row("TOK"), "TOK");
    }

    #[test]
    fn a_list_offers_every_native_provider_with_or_without_an_inventory() {
        let ids = |listed: Vec<(Cow<'_, ProviderInventoryEntry>, ProviderGroup)>| {
            listed
                .into_iter()
                .map(|(entry, group)| (entry.id.as_str().to_owned(), group))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(listed_with_natives(None)),
            [
                ("codex".to_owned(), ProviderGroup::Configured),
                ("copilot".to_owned(), ProviderGroup::Configured),
                ("claude".to_owned(), ProviderGroup::Configured),
            ]
        );
        let inventory = ProviderInventory {
            providers: vec![
                acp("goose", ProviderSource::AutoDetected),
                native("claude"),
                acp("zed", ProviderSource::Manual),
            ],
        };
        assert_eq!(
            ids(listed_with_natives(Some(&inventory))),
            [
                ("codex".to_owned(), ProviderGroup::Configured),
                ("copilot".to_owned(), ProviderGroup::Configured),
                ("claude".to_owned(), ProviderGroup::Configured),
                ("zed".to_owned(), ProviderGroup::Configured),
                ("goose".to_owned(), ProviderGroup::Detected),
            ]
        );
    }

    #[test]
    fn the_approval_posture_cycles_and_wraps() {
        assert_eq!(
            next_acp_permissions(AcpPermissions::Ask),
            AcpPermissions::DontAsk
        );
        assert_eq!(
            next_acp_permissions(AcpPermissions::AllowAll),
            AcpPermissions::Ask
        );
        assert_eq!(
            next_acp_permissions(AcpPermissions::Unknown),
            AcpPermissions::Ask
        );
    }

    #[test]
    fn a_drafts_debug_names_its_variables_and_tells_no_value() {
        let draft = ManualDraft {
            env: vec!["TOKEN=hunter2".to_owned(), "PARTIAL".to_owned()],
            ..ManualDraft::default()
        };
        let told = format!("{draft:?}");
        assert!(told.contains("TOKEN") && told.contains("PARTIAL"), "{told}");
        assert!(!told.contains("hunter2"), "{told}");
    }

    #[test]
    fn a_channel_is_the_one_chosen_else_the_one_installed_from_else_the_default() {
        let mut entry = catalog_entry("opencode", true);
        let mut registry = acp("opencode", ProviderSource::Registry);
        registry.registry = Some(install("1.0.0", None));
        let inventory = ProviderInventory {
            providers: vec![registry],
        };
        assert_eq!(
            registry_channel(&entry, None, Some(&inventory)),
            Some(AcpChannel::Binary),
            "the inventory names no install the catalog knows of"
        );
        entry.installed_version = Some("1.0.0".to_owned());
        assert_eq!(
            registry_channel(&entry, None, Some(&inventory)),
            Some(AcpChannel::Npx),
            "an update keeps to the channel installed from"
        );
        assert_eq!(
            registry_channel(&entry, None, None),
            Some(AcpChannel::Binary)
        );
        assert_eq!(
            registry_channel(&entry, Some(AcpChannel::Binary), Some(&inventory)),
            Some(AcpChannel::Binary)
        );
        assert_eq!(
            registry_channel(&entry, Some(AcpChannel::Uvx), None),
            Some(AcpChannel::Binary),
            "a channel it does not offer is no choice"
        );
        entry.default_channel = None;
        assert_eq!(
            registry_channel(&entry, None, None),
            Some(AcpChannel::Binary)
        );
    }

    #[test]
    fn only_a_binary_with_no_published_checksum_downloads_unverified() {
        let mut entry = catalog_entry("kimi", true);
        entry.checksum_published = Some(false);
        assert!(download_unverified(&entry, Some(AcpChannel::Binary)));
        assert!(!download_unverified(&entry, Some(AcpChannel::Npx)));
        entry.checksum_published = Some(true);
        assert!(!download_unverified(&entry, Some(AcpChannel::Binary)));
    }

    #[test]
    fn a_new_definition_says_what_it_overrides_and_refuses_one_written_already() {
        let mut registry = acp("opencode", ProviderSource::Registry);
        registry.registry = Some(install("1.2.0", None));
        let detected = acp("goose", ProviderSource::AutoDetected);
        let mut manual = acp("mine", ProviderSource::Manual);
        manual.manual = Some(ManualAcpProvider {
            display_name: None,
            acp: AcpLaunch {
                command: "mine".to_owned(),
                args: Vec::new(),
                env: AcpEnv::default(),
            },
        });
        let inventory = ProviderInventory {
            providers: vec![registry, detected, manual],
        };
        let inventory = Some(&inventory);
        assert_eq!(
            manual_would_override(inventory, "opencode").as_deref(),
            Some("Overrides registry v1.2.0")
        );
        assert_eq!(
            manual_would_override(inventory, " goose ").as_deref(),
            Some("Overrides detected binary")
        );
        assert_eq!(manual_would_override(inventory, "mine"), None);
        assert_eq!(manual_would_override(inventory, "Not An Id"), None);
        assert_eq!(manual_would_override(inventory, "fresh"), None);

        let mine = ProviderId::new("mine");
        let refusal = defined_already(inventory, None, &mine).expect("mine is written already");
        assert_eq!(refusal.field, ManualField::Id);
        assert_eq!(
            defined_already(inventory, Some(&mine), &mine),
            None,
            "editing it rewrites it"
        );
        assert_eq!(
            defined_already(inventory, None, &ProviderId::new("opencode")),
            None
        );
    }

    #[test]
    fn an_entry_offers_an_install_or_an_update_and_asks_first_where_quarantined() {
        let mut entry = catalog_entry("beta", true);
        let state = RegistryEntryState::of(&entry, None, false);
        assert_eq!(state, RegistryEntryState::Offered(RegistryAct::Install));
        assert_eq!(
            state.press(&entry, Some(AcpChannel::Npx), None),
            RegistryPress::Ask {
                act: RegistryAct::Install,
                channel: Some(AcpChannel::Npx),
            }
        );

        entry.installed_version = Some("0.9.0".to_owned());
        entry.quarantine_reason = Some("Pulled upstream".to_owned());
        let state = RegistryEntryState::of(&entry, None, false);
        assert_eq!(state, RegistryEntryState::Offered(RegistryAct::Update));
        assert_eq!(state.press(&entry, None, None), RegistryPress::Arm);
        let armed = RegistryEntryState::of(&entry, None, true);
        assert_eq!(armed, RegistryEntryState::Armed(RegistryAct::Update));
        assert_eq!(
            armed.press(&entry, Some(AcpChannel::Npx), None),
            RegistryPress::Ask {
                act: RegistryAct::Update,
                channel: Some(AcpChannel::Npx),
            },
            "an update goes through the channel the reader chose"
        );
        assert_eq!(
            armed.press(&entry, None, None),
            RegistryPress::Ask {
                act: RegistryAct::Update,
                channel: None,
            },
            "and else keeps to the one installed from"
        );
        assert_eq!(
            RegistryEntryState::of(&entry, Some(RegistryAct::Update), true)
                .press(&entry, None, None),
            RegistryPress::Nothing
        );

        entry.installed_version = Some("1.0.0".to_owned());
        assert_eq!(
            RegistryEntryState::of(&entry, None, false),
            RegistryEntryState::UpToDate
        );
        assert_eq!(
            RegistryEntryState::of(&catalog_entry("alpha", false), None, false),
            RegistryEntryState::Unsupported
        );
        assert_eq!(
            quarantine_question(RegistryAct::Update, "Pulled upstream.", "Press Enter"),
            "Quarantined: Pulled upstream. Press Enter again to update anyway."
        );
    }

    fn offering(id: &str, version: Option<&str>) -> ProviderInventoryEntry {
        let mut entry = acp(id, ProviderSource::Registry);
        entry.registry = Some(install("1.0.0", version));
        entry
    }

    #[test]
    fn an_update_from_the_details_reads_the_catalog_and_asks_first_where_quarantined() {
        let beta = offering("beta", Some("1.0.0"));
        let provider = beta.id.clone();
        let mut catalog = RegistryCatalog {
            entries: vec![catalog_entry("beta", true)],
            stale: false,
            fetched_at_millis: 0,
        };
        let mut updates = DetailsUpdates::default();

        assert_eq!(
            updates.press(&offering("beta", None), 1),
            UpdateStep::Nothing,
            "no update offered, nothing to update"
        );
        assert_eq!(updates.press(&beta, 1), UpdateStep::ReadCatalog(1));
        assert!(updates.is_running(&provider));
        assert_eq!(updates.press(&beta, 9), UpdateStep::Nothing);
        assert_eq!(
            updates.take_catalog(1, Ok(&catalog), 2),
            Some((provider.clone(), UpdateStep::Update(2))),
            "nothing quarantined updates at once"
        );
        assert_eq!(updates.settle(2), Some(provider.clone()));
        assert!(!updates.any_running());

        catalog.entries[0].quarantine_reason = Some("Pulled upstream".to_owned());
        assert_eq!(updates.press(&beta, 3), UpdateStep::ReadCatalog(3));
        assert_eq!(updates.take_catalog(99, Ok(&catalog), 4), None);
        assert_eq!(
            updates.take_catalog(3, Ok(&catalog), 4),
            Some((provider.clone(), UpdateStep::Asking))
        );
        let question = updates.question(&beta).expect("asked");
        assert_eq!(
            question.sentence("Press Enter again"),
            "The ACP registry quarantined v1.0.0: Pulled upstream. Press Enter again to update \
             anyway."
        );
        assert!(!updates.is_running(&provider));
        updates.cancel(&provider);
        assert_eq!(updates.question(&beta), None, "cancelling takes it back");

        assert_eq!(updates.press(&beta, 5), UpdateStep::ReadCatalog(5));
        updates.take_catalog(5, Ok(&catalog), 6);
        assert_eq!(
            updates.press(&beta, 7),
            UpdateStep::Update(7),
            "pressing again is the reader's word"
        );

        let gamma = offering("gamma", Some("2.0.0"));
        assert_eq!(updates.press(&gamma, 8), UpdateStep::ReadCatalog(8));
        assert_eq!(
            updates.take_catalog(8, Err("The registry is offline."), 9),
            Some((
                gamma.id.clone(),
                UpdateStep::Failed("Couldn't update it. The registry is offline.".to_owned())
            ))
        );
        assert!(!updates.is_running(&gamma.id));
    }

    #[test]
    fn an_update_judged_by_a_stale_catalog_says_it_is_offline_and_asks() {
        let beta = offering("beta", Some("1.0.0"));
        let catalog = RegistryCatalog {
            entries: vec![catalog_entry("beta", true)],
            stale: true,
            fetched_at_millis: 0,
        };
        let mut updates = DetailsUpdates::default();
        updates.press(&beta, 1);
        assert_eq!(
            updates.take_catalog(1, Ok(&catalog), 2),
            Some((beta.id.clone(), UpdateStep::Asking)),
            "what was read before is not taken as fresh"
        );
        let question = updates.question(&beta).expect("asked");
        assert!(question.offline && question.quarantine.is_none());
        assert_eq!(
            question.reasons(),
            [
                "Offline: whether v1.0.0 is quarantined is judged by what the ACP registry said \
              when last read."
            ]
        );
        assert_eq!(
            question.advice(),
            "Update to it only if you trust this release."
        );
        assert_eq!(updates.press(&beta, 3), UpdateStep::Update(3));
    }

    #[test]
    fn a_question_stands_only_while_the_version_asked_about_is_offered() {
        let beta = offering("beta", Some("1.0.0"));
        let question = UpdateQuestion {
            version: "1.0.0".to_owned(),
            quarantine: Some("Pulled".to_owned()),
            offline: false,
        };
        let mut updates = DetailsUpdates::<u64>::default();
        updates.ask(&beta.id, question.clone());
        let newer = offering("beta", Some("1.1.0"));
        assert_eq!(updates.question(&newer), None, "another version is offered");
        assert_eq!(
            updates.press(&newer, 1),
            UpdateStep::ReadCatalog(1),
            "so pressing reads the catalog for it afresh"
        );

        updates.ask(&beta.id, question);
        updates.forget_withdrawn(&ProviderInventory {
            providers: vec![offering("beta", None)],
        });
        assert_eq!(updates.question(&beta), None, "the update was withdrawn");
    }

    #[test]
    fn a_refused_act_says_what_it_couldnt_do_and_a_conflict_that_it_couldnt_now() {
        assert_eq!(
            act_failed_words("uninstall", "A session of it is working.", true),
            "Couldn't uninstall it now. A session of it is working."
        );
        assert_eq!(
            act_failed_words("save", "Nope.", false),
            "Couldn't save it. Nope."
        );
        assert_eq!(
            registry_read_failed_words("Offline.", true),
            "Couldn't refresh the ACP registry. Offline."
        );
    }

    #[test]
    fn a_form_holding_names_and_values_apart_names_the_row_at_fault() {
        let draft = ManualDraft {
            id: "my-acp".to_owned(),
            command: "my-acp".to_owned(),
            ..ManualDraft::default()
        };
        let (_, definition) = draft
            .definition_with_env(&[("", ""), ("TOKEN", "x")])
            .unwrap();
        assert_eq!(
            definition.acp.env.variables().collect::<Vec<_>>(),
            [("TOKEN", "x")]
        );
        let row = |env: &[(&str, &str)]| {
            let refusal = draft.definition_with_env(env).unwrap_err();
            (refusal.field, refusal.row)
        };
        assert_eq!(
            row(&[("A", "1"), ("", "orphan")]),
            (ManualField::Environment, Some(1))
        );
        assert_eq!(
            row(&[("A", "1"), ("A", "2")]),
            (ManualField::Environment, Some(1))
        );
        assert_eq!(
            row(&[("", ""), ("BAD=NAME", "1")]),
            (ManualField::Environment, Some(1)),
            "a name the Server refuses is the row holding it"
        );
        let refusal = ManualDraft {
            env: vec!["=orphan".to_owned()],
            ..draft.clone()
        }
        .definition()
        .unwrap_err();
        assert_eq!(refusal.message, "Name this variable");
    }

    #[test]
    fn an_id_is_refused_in_the_words_a_draft_refuses_it_with() {
        let said = id_refusal("Codex").expect("not a slug");
        let draft = ManualDraft {
            id: "Codex".to_owned(),
            ..ManualDraft::default()
        };
        assert_eq!(draft.definition().unwrap_err().message, said);
        assert_eq!(id_refusal("my-acp"), None);
    }

    #[test]
    fn updates_check_summary_reports_up_to_date_available_and_stale_prefix() {
        assert_eq!(
            updates_check_summary(None, false),
            "Every installed provider is up to date."
        );
        assert_eq!(
            updates_check_summary(None, true),
            "Offline: updates are judged by what the ACP registry offered when last read. \
             Every installed provider is up to date."
        );

        let none_available = ProviderInventory {
            providers: vec![native_floor_entry("codex"), offering("opencode", None)],
        };
        assert_eq!(
            updates_check_summary(Some(&none_available), false),
            "Every installed provider is up to date."
        );

        let mut opencode = offering("opencode", Some("1.5.0"));
        opencode.display_name = "OpenCode".to_owned();
        let mut qwen = offering("qwen-code", Some("2.0.0"));
        qwen.display_name = "Qwen Code".to_owned();
        let available = ProviderInventory {
            providers: vec![native_floor_entry("codex"), opencode, qwen],
        };
        assert_eq!(
            updates_check_summary(Some(&available), false),
            "Updates available: OpenCode v1.5.0, Qwen Code v2.0.0."
        );
        assert_eq!(
            updates_check_summary(Some(&available), true),
            "Offline: updates are judged by what the ACP registry offered when last read. \
             Updates available: OpenCode v1.5.0, Qwen Code v2.0.0."
        );
    }

    #[test]
    fn enablement_key_reset_and_diagnostic_keys_cover_native_acp_and_unknown() {
        let codex = native_floor_entry("codex");
        assert_eq!(enablement_key(&codex), keys::PROVIDER_CODEX_ENABLED);
        assert_eq!(
            enablement_reset(&codex),
            Some(SettingMutation::ProviderCodexEnabled { value: None })
        );
        assert_eq!(
            provider_diagnostic_keys(&codex),
            vec![
                keys::PROVIDER_CODEX_ENABLED.to_owned(),
                keys::PROVIDER_CODEX_REASONING_SUMMARY.to_owned(),
                keys::PROVIDER_CODEX_APPROVAL_POLICY.to_owned(),
                keys::PROVIDER_CODEX_SANDBOX_MODE.to_owned(),
            ]
        );

        let copilot = native_floor_entry("copilot");
        assert_eq!(
            provider_diagnostic_keys(&copilot),
            vec![
                keys::PROVIDER_COPILOT_ENABLED.to_owned(),
                keys::PROVIDER_COPILOT_PERMISSIONS.to_owned(),
            ],
            "Experimental provider.copilot.fusionTiers stays in Experimental, not Providers"
        );

        let acp = offering("opencode", None);
        assert_eq!(enablement_key(&acp), "provider.opencode.enabled");
        assert_eq!(
            enablement_reset(&acp),
            Some(SettingMutation::ProviderAcp {
                provider: ProviderId::new("opencode"),
                pin: AcpProviderPin::Enabled(None),
            })
        );
        assert_eq!(
            provider_diagnostic_keys(&acp),
            vec![
                "provider.opencode.enabled".to_owned(),
                "provider.opencode.displayName".to_owned(),
                "provider.opencode.permissions".to_owned(),
                "provider.opencode.acp".to_owned(),
            ]
        );

        let mut unknown = offering("future", None);
        unknown.kind = ProviderKind::Unknown;
        assert_eq!(enablement_key(&unknown), "provider.future.enabled");
        assert_eq!(enablement_reset(&unknown), None);
        assert_eq!(
            provider_diagnostic_keys(&unknown),
            vec!["provider.future.enabled".to_owned()]
        );
    }
}
