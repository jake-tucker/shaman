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

use shaman_protocol::{
    AcpPermissions, AcpProviderPin, ApprovalPosture, EffectiveSettings, NATIVE_PROVIDER_IDS,
    ProviderCatalogStatus, ProviderId, ProviderInventory, ProviderInventoryEntry, ProviderKind,
    ProviderSource, RegistryInstall, RegistryUpdate, SettingMutation,
    settings::{SCHEMA, SettingDescriptor, keys, provider_enablement, provider_settings},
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

/// The group `entry` stands in.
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
        .filter_map(|shadowed| match shadowed {
            ProviderSource::Registry => Some(match &entry.registry {
                Some(install) => format!("Overrides registry v{}", install.version),
                None => "Overrides registry install".to_owned(),
            }),
            ProviderSource::AutoDetected => Some("Overrides detected binary".to_owned()),
            ProviderSource::Manual => Some("Overrides manual definition".to_owned()),
            ProviderSource::Native => None,
        })
        .collect()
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

/// The note an update the Server refused leaves, `message` saying why.
pub fn update_failed_words(message: &str) -> String {
    format!("Couldn't update. {message}")
}

/// The footer's note after a check for updates: none where the ACP Registry
/// answered afresh, and where Shaman could only offer what it read before,
/// that it is offline.
pub fn updates_checked_words(stale: bool) -> Option<&'static str> {
    stale.then_some("Offline: updates are judged by what the ACP registry offered when last read.")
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

/// Every other Setting configuring a Native Provider, its Enablement and
/// Approval Posture left out: Codex's "Reasoning summary".
pub fn other_provider_settings(provider: &ProviderId) -> Vec<&'static SettingDescriptor> {
    let posture = approval_posture_settings(provider);
    provider_settings(provider)
        .into_iter()
        .filter(|descriptor| !posture.iter().any(|posture| posture.key == descriptor.key))
        .collect()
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
}
