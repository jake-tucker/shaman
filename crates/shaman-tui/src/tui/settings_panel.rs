//! The settings panel: the tabs it splits its rows across, one row per Setting
//! or Provider, and the typed mutation an edit of one emits.
//!
//! The panel holds no copy of what a Setting is worth. Rows read their values
//! off the latest effective-settings snapshot, so an edit's round trip through
//! the server is what moves a row — the panel never shows a value the Config
//! Document does not yet carry.
//!
//! Six tabs split the listing. All but Providers are the schema filtered to
//! their own group, so a Setting added to any appears with no work, save one
//! governing the desktop app alone: a TUI lists and offers only the Settings
//! that govern it. Which tab a Setting lands on is the Setting's own
//! declaration in the schema, so the panel maps groups to tabs and invents no
//! grouping of its own.
//!
//! Providers is built from the Providers the Client's own Server hosts, as
//! its inventory last told them (ADR-0091): one row per Provider, each row
//! standing for that Provider's Enablement. The Providers the reader has set
//! up come first — the Native Providers in their fixed order, always, then
//! every ACP Provider installed from the ACP Registry or defined by hand, by
//! ID — and those Shaman only found on this machine wait apart beneath them
//! until turned on. At the foot stand the ways to add more: browsing the ACP
//! Registry, defining a Provider by hand, and checking the ACP Registry for
//! updates, which is the one thing here that reaches past this machine, so
//! opening the tab never does.
//!
//! Everything else a Provider is configured by is the Provider's own, so it
//! never joins the list: the reader steps in from the Provider's row onto its
//! Settings and the acts its source allows — updating or uninstalling an
//! install, editing or removing a definition by hand, re-checking it — and
//! back out again, and the list of Providers stays one line apiece. An act
//! that cannot be taken back asks twice. Where the keys stand is view state
//! and nothing more — the panel forgets it on close — and it is one state
//! however the panel is drawn: a wide panel lists the Provider's Settings in
//! the pane beside the Providers, and a narrow one, with no pane to spare,
//! lists them in the Providers' place.
//!
//! The Providers tab is a surface presenting the Providers themselves, so
//! arriving on it re-reads their Availability through the same Model catalog
//! listing the picker asks for, and their inventory beside it. What that read
//! finds is the panel's own to keep, alongside the rest of its ephemeral
//! state: a Provider row reads it, and each arrival asks again rather than
//! trusting the last answer. Enablement decides who is asked — a Provider the
//! reader turned off is never consulted, so its row reports the choice and
//! never a condition Shaman did not look for.
//!
//! The reader may also point at the panel. Drawing is the only thing that knows
//! how tall the box came out and which rows the window put on screen, so the
//! frame leaves its geometry here and a click resolves against that, the way a
//! click in the transcript resolves against the viewport it drew. What a
//! pointer can reach stops there: a tab label shows that tab and a row takes
//! the focus, because every edit runs through the focused Setting and pointing
//! at a row is not asking for one.

use std::{borrow::Cow, cell::RefCell, ops::Range};

use shaman_client_model::provider_management::{
    AvailabilityWords, DetailsUpdates, EDIT_DEFINITION, ProviderGroup, REMOVAL_KEEPS_SESSIONS,
    RegistryAct, RemovalKind, UNVERIFIED_CHECKSUM, UpdateStep, acp_permissions_change,
    acp_permissions_reset, act_failed_words, availability_words, checksum_unverified, enabled_in,
    enablement_change, enablement_key as provider_enablement_key, enablement_reset, env_names_line,
    launch_line, listed_with_natives, next_acp_permissions, provider_diagnostic_keys,
    read_failed_words, refusal_sentence, removal, shadowed_words, source_words, update_words,
    updates_check_failed_words, updates_check_summary,
};
use shaman_client_model::settings::{PANEL_GROUPS, group_descriptors, panel_group_index};

use crate::protocol::{
    ClientKind, EffectiveSettings, ManualAcpProvider, ModelCatalog, ProviderCatalogStatus,
    ProviderId, ProviderInventoryEntry, ProviderKind, ProviderSource, ProviderUnavailability,
    RegistryCatalog, SettingMutation,
    settings::{
        AcpProviderSetting, NumericSettingChoice, SCHEMA, SettingChoiceSurface, SettingDescriptor,
        SettingGroup, TextListSettingChoice, TextSettingChoice, keys, provider_enablement,
        provider_settings,
    },
};

mod rows;

pub(super) use rows::RowList;

use super::{
    ModelListRequest,
    commands::NumericDigit,
    list_editor::{ListEditor, ListEditorView},
    list_window::ListWindow,
    provider_management::{
        InventoryHold, ProviderAsk, ProviderFailure, ProviderManaged, ProviderRequest,
    },
    text_editor::TextEditor,
};

/// What a row reports about a Provider the read in force asked about and the
/// answer passed over. Nothing came back for it, which is Shaman's problem to
/// report rather than a condition of the Provider — and reporting it is what
/// ends the read, because a row may not wait for an answer already given.
const UNANSWERED_PROVIDER: &str = "the model catalog answered for no such provider";

/// Stands in for a value the effective settings hold but the Setting can
/// neither name nor spell, so a row says what it knows rather than claiming a
/// wrong value.
const UNNAMED_VALUE: &str = "unknown";

/// What an act asking twice says in its row's value column once asked once.
const CONFIRM: &str = "Enter to confirm";

/// One tab of the panel, which is one group of Settings under the name the
/// reader picks it out by.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SettingsTab {
    #[default]
    General,
    Appearance,
    Transcript,
    Providers,
    Integrations,
    SourceControl,
    Orchestration,
    RemoteAccess,
    Experimental,
}

impl SettingsTab {
    /// Every tab, in the order the tab bar draws them and Left and Right walk
    /// them. The default is where an opening panel lands.
    pub(super) const ALL: &'static [Self] = &[
        Self::from_group(PANEL_GROUPS[0]),
        Self::from_group(PANEL_GROUPS[1]),
        Self::from_group(PANEL_GROUPS[2]),
        Self::from_group(PANEL_GROUPS[3]),
        Self::from_group(PANEL_GROUPS[4]),
        Self::from_group(PANEL_GROUPS[5]),
        Self::from_group(PANEL_GROUPS[6]),
        Self::from_group(PANEL_GROUPS[7]),
        Self::from_group(PANEL_GROUPS[8]),
    ];

    const fn from_group(group: SettingGroup) -> Self {
        match group {
            SettingGroup::General => Self::General,
            SettingGroup::Appearance => Self::Appearance,
            SettingGroup::Transcript => Self::Transcript,
            SettingGroup::Providers => Self::Providers,
            SettingGroup::Integrations => Self::Integrations,
            SettingGroup::SourceControl => Self::SourceControl,
            SettingGroup::Orchestration => Self::Orchestration,
            SettingGroup::RemoteAccess => Self::RemoteAccess,
            SettingGroup::Experimental => Self::Experimental,
        }
    }

    pub(super) fn title(self) -> &'static str {
        self.group().label()
    }

    /// The group of Settings this tab is the surface for.
    const fn group(self) -> SettingGroup {
        match self {
            Self::General => SettingGroup::General,
            Self::Appearance => SettingGroup::Appearance,
            Self::Transcript => SettingGroup::Transcript,
            Self::Providers => SettingGroup::Providers,
            Self::Integrations => SettingGroup::Integrations,
            Self::SourceControl => SettingGroup::SourceControl,
            Self::Orchestration => SettingGroup::Orchestration,
            Self::RemoteAccess => SettingGroup::RemoteAccess,
            Self::Experimental => SettingGroup::Experimental,
        }
    }

    /// Where this tab sits in the bar, which is also where the panel keeps the
    /// row the reader left focused on it.
    fn position(self) -> usize {
        panel_group_index(self.group())
    }
}

/// What the row heading General is called.
const SOFTWARE_UPDATE: &str = "Software update";

/// What the row heading General says of how the software update stands, as
/// last heard.
#[derive(Clone, Debug)]
pub(super) struct SoftwareUpdateRow {
    /// Its value column.
    pub(super) status: String,
    /// What the Details pane says of it.
    pub(super) details: String,
}

impl Default for SoftwareUpdateRow {
    fn default() -> Self {
        Self {
            status: super::update::not_checked(),
            details: String::new(),
        }
    }
}

/// Where the panel is and what it last heard, which is all the state an edit
/// needs: the values themselves live in the snapshot.
#[derive(Clone, Debug, Default)]
pub(super) struct SettingsPanel {
    open: bool,
    /// How the software update stands, for the row heading General.
    software_update: SoftwareUpdateRow,
    /// The tab the panel is showing.
    tab: SettingsTab,
    /// Where the reader stands on each tab, kept apart so hopping to the
    /// Providers tab and back does not cost them their place in General.
    /// Ephemeral by design: an opening panel always starts at the first tab's
    /// top row.
    places: [TabPlace; SettingsTab::ALL.len()],
    /// Where the reader stands among the focused Provider's own Settings.
    /// Ephemeral like the tab places: an opening panel has the keys on the
    /// Providers themselves, so the reader always meets the same short list.
    provider_place: ProviderPlace,
    /// What the Availability read in force found, one entry per Provider it
    /// asked about — which is every enabled Provider and no other. A Provider
    /// with no entry here is one nothing has been read about, and its row says
    /// as much by saying nothing.
    availability: Vec<ProviderReading>,
    /// The catalog listing those readings are waiting on. Answers to any other
    /// listing are somebody else's: a reader who left the tab and came back has
    /// asked again, and the older answer must not settle the newer question.
    awaited_listing: Option<ModelListRequest>,
    /// Why the last edit never reached the Config Document. Cleared by the
    /// next edit, so a stale complaint never outlives the attempt that earned
    /// it.
    error: Option<String>,
    /// What the last act on a Provider came to, said as the error is and
    /// cleared as it is.
    note: Option<String>,
    /// The act asked once that asking again confirms, on the Provider it
    /// would act on. Any move takes it back.
    armed: Option<(ProviderId, ServerAct)>,
    /// The acts on Providers asked from here and not yet answered, but
    /// updates.
    acts: Vec<PendingAct>,
    /// The updates asked from a Provider's own items: each reads the ACP
    /// Registry's catalog first, and asks the reader's word before installing
    /// what the ACP Registry quarantined.
    updates: DetailsUpdates<ProviderRequest>,
    /// The update check asked from here and not yet answered.
    update_check: Option<ProviderRequest>,
    /// Where the frame in force drew the tab bar and the rows, which is what a
    /// pointer resolves against. Rendering leaves it here, so it is held behind
    /// a cell rather than taken by an edit.
    layout: RefCell<PanelLayout>,
    numeric_editor: Option<NumericEditor>,
    list_editor: Option<ListEditor>,
    text_editor: Option<TextEditor>,
}

/// One act on a Provider asked from the panel, under `request`.
#[derive(Clone, Debug)]
struct PendingAct {
    request: ProviderRequest,
    provider: ProviderId,
    act: ServerAct,
}

/// Where the reader stands on one tab: the row focus is on, and the window
/// over the tab's rows, which a tab the reader comes back to keeps as they
/// left it.
#[derive(Clone, Debug, Default)]
struct TabPlace {
    focus: usize,
    /// What the focus stands on by identity, on the Providers tab, which
    /// holds it however the rows around it move.
    anchor: Option<Anchor>,
    window: ListWindow,
}

/// Where the reader stands among the focused Provider's own Settings: the one
/// the pane picks out and details, the window a narrow panel lists them
/// through, and whether the keys have stepped in onto them from the
/// Provider's row. It belongs to the Provider focus stands on, so focus moving
/// to another Provider starts that Provider's Settings afresh at the first.
#[derive(Clone, Debug, Default)]
struct ProviderPlace {
    entered: bool,
    focus: usize,
    window: ListWindow,
}

impl ProviderPlace {
    /// A place at the first Setting, the keys still on the Providers, and a
    /// window that opens at the head of the list.
    fn fresh() -> Self {
        let place = Self::default();
        place.window.open();
        place
    }
}

/// Which keys the panel answers to, which is the one thing the keymap has to
/// know about it: stepped in onto a Provider's own Settings, the keys that
/// walk the tabs and close the panel step back out to the Providers instead.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum PanelKeys {
    /// The rows of the tab being shown.
    #[default]
    Rows,
    RemoteAccess,
    /// The focused Provider's own Settings.
    ProviderSettings,
}

#[derive(Clone, Debug)]
struct NumericEditor {
    choice: NumericSettingChoice,
    input: String,
    error: Option<&'static str>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct NumericEditorView<'a> {
    pub(super) label: &'static str,
    pub(super) input: &'a str,
    pub(super) error: Option<&'static str>,
}

/// One tab as the tab bar draws it.
#[derive(Clone, Copy, Debug)]
pub(super) struct SettingsTabLabel {
    pub(super) tab: SettingsTab,
    pub(super) title: &'static str,
    pub(super) active: bool,
}

/// Where a frame drew the panel's pointable surfaces. Everything here is
/// terminal geometry the drawing decided, which is why drawing is what records
/// it; a panel nothing has drawn yet answers no click, because a layout that
/// claimed a geometry it had not drawn would move the focus somewhere the
/// reader never pointed.
#[derive(Clone, Debug, Default)]
pub(super) struct PanelLayout {
    /// The columns inside the box's border, so a click on the border or on the
    /// screen the overlay covers lands on nothing.
    columns: Range<u16>,
    /// The tab bar, where the box had the room to draw one.
    tabs: Option<TabBar>,
    /// The rows of the tab being shown, where any were drawn at all.
    rows: Option<RowWindow>,
    /// The focused Provider's own Settings, where any were drawn: in the pane
    /// beside the Providers, or in their place.
    provider_settings: Option<RowWindow>,
}

/// The tab bar as one frame drew it: the row it went on, and the columns each
/// label fills.
#[derive(Clone, Debug)]
pub(super) struct TabBar {
    pub(super) row: u16,
    pub(super) labels: Vec<TabSpan>,
}

/// One tab label as the bar drew it: the tab it names and the columns it fills.
#[derive(Clone, Debug)]
pub(super) struct TabSpan {
    pub(super) tab: SettingsTab,
    pub(super) columns: Range<u16>,
}

/// The rows as one frame drew them: where they began, which row of the tab the
/// first of them was, how many followed, and the columns they were drawn
/// across. A tab is longer than the box has room for, so a pointer means
/// nothing without knowing which of its rows the window put on screen; and a
/// wide panel draws a pane beside them, so a pointer at the same height is not
/// necessarily on a row.
#[derive(Clone, Debug)]
pub(super) struct RowWindow {
    pub(super) top: u16,
    pub(super) first: usize,
    pub(super) count: u16,
    pub(super) columns: Range<u16>,
}

/// What the pointer landed on, which is a tab to show or a row to focus and
/// never anything a reader has to undo.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PanelHit {
    Tab(SettingsTab),
    Row(usize),
    ProviderSetting(usize),
}

impl PanelLayout {
    /// The geometry one frame drew, out of the parts the drawing decided: what
    /// a valid layout is stays here rather than with whoever assembled it. A
    /// layout begins as the box and its tab bar, and takes each list a pointer
    /// can land on by name.
    pub(super) fn new(columns: Range<u16>, tabs: Option<TabBar>) -> Self {
        Self {
            columns,
            tabs,
            rows: None,
            provider_settings: None,
        }
    }

    /// The layout with the rows of the tab being shown where `rows` says.
    pub(super) fn with_rows(self, rows: Option<RowWindow>) -> Self {
        Self { rows, ..self }
    }

    /// The layout with the focused Provider's own Settings where `rows` says.
    pub(super) fn with_provider_settings(self, rows: Option<RowWindow>) -> Self {
        Self {
            provider_settings: rows,
            ..self
        }
    }

    fn hit(&self, column: u16, row: u16) -> Option<PanelHit> {
        if !self.columns.contains(&column) {
            return None;
        }
        if let Some(bar) = &self.tabs
            && bar.row == row
            && let Some(span) = bar
                .labels
                .iter()
                .find(|span| span.columns.contains(&column))
        {
            return Some(PanelHit::Tab(span.tab));
        }
        if let Some(index) = self.rows.as_ref().and_then(|rows| rows.hit(column, row)) {
            return Some(PanelHit::Row(index));
        }
        self.provider_settings
            .as_ref()
            .and_then(|rows| rows.hit(column, row))
            .map(PanelHit::ProviderSetting)
    }
}

impl RowWindow {
    /// Which of the listed rows a pointer at `column` and `row` is on, and
    /// none for a pointer beside or past them.
    fn hit(&self, column: u16, row: u16) -> Option<usize> {
        if !self.columns.contains(&column) {
            return None;
        }
        let offset = row.checked_sub(self.top)?;
        (offset < self.count).then(|| self.first.saturating_add(usize::from(offset)))
    }
}

/// One row as the panel presents it: what it is called, what it is worth, and
/// whether that value is the reader's own choice or the built-in default.
#[derive(Clone, Debug)]
pub(super) struct SettingRow {
    pub(super) label: String,
    /// The Provider this row presents, where the row is a Provider rather
    /// than one of its Settings, and its kind where known. Rendering uses the
    /// identity for Provider presentation such as an optional icon without
    /// inferring it from the display name.
    pub(super) provider: Option<(ProviderId, Option<ProviderKind>)>,
    pub(super) value: RowValue,
    pub(super) pinned: bool,
    /// Whether this is the row focus stands on in its list, which is the one
    /// the keys act on while that list holds them and the one they come back
    /// to while it does not.
    pub(super) selected: bool,
    /// What opening this row leads to, which is what Enter does on it and so
    /// what a footer has to teach.
    pub(super) opens: RowOpens,
    pub(super) availability: RowAvailability,
}

/// What opening a row leads to: nothing, a surface where its value is chosen,
/// the Provider's own Settings it stands at the head of, or an act.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RowOpens {
    Nothing,
    Choice,
    ProviderSettings,
    Act,
}

/// What a row does once opened, beyond what the panel does itself, for the
/// caller to carry out.
pub(super) enum RowOpened {
    /// Show the surface the focused Setting's value is chosen at.
    Choice(SettingChoiceSurface),
    /// One of the ways to add or update Providers at the foot of the tab.
    Providers(ProvidersAction),
    /// Ask the Server for the ACP Registry's catalog, as it read it lately,
    /// under `request`: an update reads it first to learn whether what it
    /// installs is quarantined.
    ReadRegistry(ProviderRequest),
    /// Open `/update`, from the row heading General.
    SoftwareUpdate,
    /// Cycle the focused Setting's value, as Space does.
    Cycle,
    /// Ask the Server to act on a Provider under `request`.
    Act {
        request: ProviderRequest,
        provider: ProviderId,
        ask: ProviderAsk,
    },
    /// Open the manual form on the reader's definition of `provider`.
    Edit {
        provider: ProviderId,
        definition: ManualAcpProvider,
    },
    /// Re-read every enabled Provider's Availability.
    Recheck,
    /// Turn on a Provider only found on this machine, as stepping in to one
    /// offers.
    Enable(SettingMutation),
}

/// One of the rows at the foot of the Providers tab, each also a key of its
/// own there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProvidersAction {
    BrowseRegistry,
    AddManual,
    CheckForUpdates,
}

impl ProvidersAction {
    const ALL: [Self; 3] = [Self::BrowseRegistry, Self::AddManual, Self::CheckForUpdates];

    fn label(self) -> &'static str {
        match self {
            Self::BrowseRegistry => "Browse ACP registry…",
            Self::AddManual => "Add manual ACP provider…",
            Self::CheckForUpdates => "Check for updates",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::BrowseRegistry => {
                "Search the ACP registry for a provider to install on this machine"
            }
            Self::AddManual => "Define an ACP provider by hand, by the command that starts it",
            Self::CheckForUpdates => {
                "Read the ACP registry afresh to learn which installed providers have updates"
            }
        }
    }
}

/// An act on a Provider the Server carries out, which the reader steps in to
/// and the panel awaits the answer to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ServerAct {
    /// Update an install from the ACP Registry.
    Update,
    /// Uninstall an install from the ACP Registry, or remove the reader's
    /// definition by hand, as the Provider's source has it: asked twice.
    Removal(RemovalKind),
}

impl ServerAct {
    /// Whether the act cannot be taken back, so the reader asks twice.
    fn asks_twice(self) -> bool {
        matches!(self, Self::Removal(_))
    }

    /// What the panel asks the Server for it.
    fn ask(self) -> ProviderAsk {
        match self {
            Self::Update => ProviderAsk::Update { channel: None },
            Self::Removal(RemovalKind::Uninstall) => ProviderAsk::Uninstall,
            Self::Removal(RemovalKind::Remove) => ProviderAsk::Remove,
        }
    }

    /// What the panel says while the Server carries it out on `name`.
    fn doing(self, name: &str) -> String {
        match self {
            Self::Update => format!("Updating {name}…"),
            Self::Removal(RemovalKind::Uninstall) => format!("Uninstalling {name}…"),
            Self::Removal(RemovalKind::Remove) => format!("Removing {name}…"),
        }
    }

    /// What the act is, in words following "Couldn't".
    fn verb(self) -> &'static str {
        match self {
            Self::Update => RegistryAct::Update.verb(),
            Self::Removal(kind) => kind.verb(),
        }
    }
}

/// What the reader may do with one Provider beyond turning it on or off from
/// its row: a Native Provider's own Settings; for an ACP Provider, turning it
/// on where it was only found, its Approval Posture, and the acts its source
/// allows — those the Server carries out, and those the panel does itself.
#[derive(Clone, Copy)]
pub(super) enum OwnItem {
    Setting(&'static SettingDescriptor),
    /// Turn on a Provider only found on this machine, which is what stepping
    /// in to one offers first.
    Enable,
    AcpPermissions,
    Act(ServerAct),
    /// Open the manual form on the reader's definition by hand.
    Edit,
    /// Re-read every enabled Provider's Availability.
    Recheck,
}

impl OwnItem {
    /// The key of the Setting it edits on `provider`, where it edits one.
    fn key(self, provider: &ProviderId) -> Option<String> {
        match self {
            Self::Setting(descriptor) => Some(descriptor.key.to_owned()),
            Self::Enable => Some(AcpProviderSetting::Enabled.key(provider)),
            Self::AcpPermissions => Some(AcpProviderSetting::Permissions.key(provider)),
            Self::Act(_) | Self::Edit | Self::Recheck => None,
        }
    }
}

impl PartialEq for OwnItem {
    /// A Setting is the one its key names.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Setting(this), Self::Setting(other)) => this.key == other.key,
            (Self::Act(this), Self::Act(other)) => this == other,
            (Self::Enable, Self::Enable)
            | (Self::AcpPermissions, Self::AcpPermissions)
            | (Self::Edit, Self::Edit)
            | (Self::Recheck, Self::Recheck) => true,
            _ => false,
        }
    }
}

impl Eq for OwnItem {}

/// What one Provider's Availability read has come to, held beside the message
/// the reader gets in full when the row is theirs to act on.
#[derive(Clone, Debug)]
struct ProviderReading {
    provider: ProviderId,
    availability: RowAvailability,
    /// How what the Provider or the read itself said reads, whole. `None`
    /// where there is nothing to say beyond the row.
    words: Option<AvailabilityWords>,
}

/// What arriving on a tab asks of Shaman. Availability is a fact about the
/// environment rather than a choice, so the surface presenting the Providers
/// re-reads it on arrival and every other arrival asks nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use]
pub(super) enum AvailabilityRead {
    /// The panel is now waiting on a catalog listing, which its caller owes it.
    Begun,
    /// Nothing was asked, so nothing is owed.
    None,
}

/// What a Provider row says about Availability. Every state but the quiet one
/// asks something of the reader, which is why the quiet one is what a Provider
/// still serving its catalog gets: Shaman reports a condition, not a heartbeat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RowAvailability {
    /// Nothing to report: a catalog that answered, a Provider nothing has been
    /// read about, and every row that is not a Provider's.
    Quiet,
    /// Being read right now, which is live work and so wears a Spinner. An
    /// act the Server is carrying out wears it too.
    Reading,
    /// Usable, with a compatibility condition worth fixing.
    Warning,
    /// Unusable until the reader fixes `reason` outside Shaman, which they do
    /// as the Provider's own fix, among what the read said, tells them.
    Unavailable { reason: ProviderUnavailability },
    /// The read itself failed, which is Shaman's problem to report rather than a
    /// condition of the Provider.
    Failed,
}

/// What a row says it is worth, which reads differently for a Setting the
/// reader cycles through values, a Provider whose row is its Enablement, a
/// heading, and an act.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum RowValue {
    /// The Setting's value, spelled the way the Setting itself spells it —
    /// borrowed for one of the values the schema names, owned for a value an
    /// Open Setting had to spell for itself.
    Choice(Cow<'static, str>),
    /// A Provider the reader has left on. The quiet state is the good one, so
    /// the row says nothing beyond the Provider's name.
    ProviderEnabled,
    /// A Provider the reader turned off — the one thing a row may claim about
    /// a Provider Shaman has not consulted.
    ProviderDisabled,
    /// A line heading a group of Providers, which focus passes over.
    Heading,
    /// A quiet word on the Setting above it, which focus passes over.
    Note,
    /// An act, with what its value column says: nothing, or that it waits on
    /// confirming.
    Act(&'static str),
}

/// What the panel says about where focus stands beyond the rows listing it:
/// everything the pane beside a wide panel presents, and what a narrow
/// panel's headline and the fix beneath it choose between.
pub(super) struct PanelFocus<'a> {
    /// Why the last edit never reached the Config Document, or why the
    /// Providers tab could not read the Providers it lists.
    pub(super) error: Option<Cow<'a, str>>,
    /// What the last act on a Provider came to, or what confirming the act
    /// asked once would do.
    pub(super) note: Option<Cow<'a, str>>,
    /// What the focused Provider's Availability read found, where it found
    /// anything to say.
    pub(super) condition: Option<Condition<'a>>,
    /// What focus stands on, as the headline names it.
    pub(super) subject: FocusSubject,
    pub(super) pinned: bool,
    /// The Provider focus stands on, on the tab presenting the Providers.
    pub(super) provider: Option<ProviderFocus>,
    /// The keys of every Setting focus speaks for: the focused Setting, or a
    /// Provider's Enablement and every Setting the Provider holds. A Config
    /// Document's diagnostic naming any of them is focus's to report.
    pub(super) speaks_for: Vec<String>,
}

/// What focus stands on, as the pane accounts for it and a narrow panel's
/// headline names it.
pub(super) enum FocusSubject {
    /// A Setting of the schema, which the pane details whole.
    Setting(&'static SettingDescriptor),
    /// Anything else: an ACP Provider's Setting, an act, or a way to add
    /// Providers, named by its key where it has one and said in a line.
    Described {
        title: String,
        key: Option<String>,
        description: Cow<'static, str>,
    },
}

impl FocusSubject {
    /// What a narrow panel's headline says of it.
    pub(super) fn headline(&self) -> String {
        match self {
            Self::Setting(descriptor) => format!("{} · {}", descriptor.key, descriptor.description),
            Self::Described {
                key: Some(key),
                description,
                ..
            } => format!("{key} · {description}"),
            Self::Described {
                key: None,
                description,
                ..
            } => description.clone().into_owned(),
        }
    }
}

/// A Provider's condition as the read in force found it, whole.
pub(super) struct Condition<'a> {
    /// What the condition comes to, in a few words.
    pub(super) headline: &'a str,
    /// What the Provider or the read said of it, and what fixes it where the
    /// Provider named a fix, a line each, whole and plain.
    pub(super) detail: &'a [String],
    /// Whether the read itself failed, which is Shaman's problem to report
    /// rather than a condition the reader fixes.
    pub(super) failed: bool,
}

impl Condition<'_> {
    /// What it says beneath its headline, in one run of words, where it says
    /// anything.
    pub(super) fn beneath(&self) -> Option<String> {
        (!self.detail.is_empty()).then(|| self.detail.join(" "))
    }
}

/// The Provider focus stands on, as a panel showing the Providers accounts
/// for it: its own row, the Enablement that row stands for, where it runs
/// from, and its further Settings and acts valued from the snapshot, the one
/// the pane picks out marked as selected among them.
pub(super) struct ProviderFocus {
    pub(super) row: SettingRow,
    /// The key a Config Document turns it on or off by.
    pub(super) enablement: String,
    pub(super) enabled: bool,
    /// What the inventory tells of it, labelled: where it runs from, what it
    /// overrides, how it is started and the names of its variables, and what
    /// is installed of it. Never a variable's value.
    pub(super) facts: Vec<(&'static str, String)>,
    pub(super) settings: Vec<SettingRow>,
    /// The item among them the pane picks out, which it details.
    pub(super) picked: Option<FocusSubject>,
    /// Whether the keys have stepped in onto the Provider's own Settings.
    pub(super) holds_keys: bool,
}

/// A Provider as the Providers tab lists it: its inventory entry — a Native
/// Provider's as Shaman knows it where no inventory has been heard — and the
/// group it is listed in.
#[derive(Clone, Debug)]
struct ListedProvider {
    entry: ProviderInventoryEntry,
    group: ProviderGroup,
}

impl ListedProvider {
    fn id(&self) -> &ProviderId {
        &self.entry.id
    }

    fn name(&self) -> &str {
        &self.entry.display_name
    }

    fn is_native(&self) -> bool {
        self.entry.id.is_native()
    }

    fn enabled(&self, settings: &EffectiveSettings) -> bool {
        enabled_in(&self.entry, settings)
    }

    /// The key a Config Document turns it on or off by.
    fn enablement_key(&self) -> String {
        provider_enablement_key(&self.entry)
    }

    fn enablement_description(&self) -> Cow<'static, str> {
        match provider_enablement(self.id()) {
            Some(descriptor) if self.is_native() => Cow::Borrowed(descriptor.description),
            _ => Cow::Borrowed(AcpProviderSetting::Enabled.descriptor().description),
        }
    }

    /// The edit turning it off where it is on and on where it is off.
    fn toggle(&self, settings: &EffectiveSettings) -> Option<SettingMutation> {
        enablement_change(&self.entry, !self.enabled(settings))
    }

    /// The edit taking its Enablement's pin out.
    fn reset_enablement(&self) -> Option<SettingMutation> {
        enablement_reset(&self.entry)
    }

    /// What the reader may do with it beyond turning it on or off from its
    /// row.
    fn own_items(&self) -> Vec<OwnItem> {
        if self.is_native() {
            return provider_settings(self.id())
                .into_iter()
                .map(OwnItem::Setting)
                .collect();
        }
        let entry = &self.entry;
        let mut items = Vec::new();
        if self.group == ProviderGroup::Detected {
            items.push(OwnItem::Enable);
        }
        items.push(OwnItem::AcpPermissions);
        if entry.registry.is_some() {
            items.push(OwnItem::Act(ServerAct::Update));
        }
        if entry.manual.is_some() {
            items.push(OwnItem::Edit);
        }
        if let Some(removal) = removal(entry) {
            items.push(OwnItem::Act(ServerAct::Removal(removal.kind)));
        }
        items.push(OwnItem::Recheck);
        items
    }

    /// What the inventory tells of it, labelled for its details.
    fn facts(&self) -> Vec<(&'static str, String)> {
        let entry = &self.entry;
        if self.is_native() {
            return Vec::new();
        }
        let mut facts = vec![("Source", source_words(entry))];
        facts.extend(
            shadowed_words(entry)
                .into_iter()
                .map(|overrides| ("", overrides)),
        );
        if let Some(launch) = &entry.launch {
            facts.push(("Command", launch_line(launch)));
            if let Some(names) = env_names_line(launch) {
                facts.push(("Env", names));
            }
        }
        if let Some(install) = &entry.registry {
            if entry.source != ProviderSource::Registry {
                facts.push((
                    "Installed",
                    format!("Registry v{} · {}", install.version, install.channel),
                ));
            }
            if let Some(version) = &install.update_available {
                facts.push(("Update", format!("v{version} available")));
            }
            if checksum_unverified(install) {
                facts.push(("Checksum", UNVERIFIED_CHECKSUM.to_owned()));
            }
        }
        facts
    }

    /// Where it runs from, what it overrides, and an install's unverified
    /// checksum, on one line, for a narrow panel's headline.
    fn source_line(&self) -> Option<String> {
        if self.is_native() {
            return None;
        }
        let entry = &self.entry;
        let unverified = entry
            .registry
            .as_ref()
            .is_some_and(checksum_unverified)
            .then(|| UNVERIFIED_CHECKSUM.to_owned());
        Some(
            std::iter::once(source_words(entry))
                .chain(shadowed_words(entry))
                .chain(unverified)
                .collect::<Vec<_>>()
                .join(" · "),
        )
    }

    /// What confirming the removal `kind` of it does, as asked once.
    fn confirmation(&self, kind: RemovalKind) -> String {
        let notes = removal(&self.entry)
            .filter(|removal| removal.kind == kind)
            .map_or_else(
                || vec![REMOVAL_KEEPS_SESSIONS.to_owned()],
                |removal| removal.notes(),
            );
        format!(
            "{} {}? {} Press Enter again to {} it.",
            kind.action(),
            self.name(),
            notes.join(" "),
            kind.action().to_lowercase()
        )
    }
}

/// The Providers the Providers tab lists, in listing order, beside the group
/// each is listed in: every Native Provider, whatever the inventory says, and
/// every ACP Provider it tells.
fn listed_providers(inventory: &InventoryHold) -> Vec<ListedProvider> {
    listed_with_natives(inventory.latest())
        .into_iter()
        .map(|(entry, group)| ListedProvider {
            entry: entry.into_owned(),
            group,
        })
        .collect()
}

/// What focus stands on among the Providers tab's rows, by identity rather
/// than by place, so focus follows a Provider the inventory moves — one turned
/// on joining the configured ones — and a second Space acts on the Provider
/// the reader picked, never one that slid into its row (ADR-0091).
#[derive(Clone, Debug, Eq, PartialEq)]
enum Anchor {
    Provider(ProviderId),
    Action(ProvidersAction),
}

/// One row of a tab before a snapshot values it.
#[derive(Clone)]
enum PanelEntry {
    /// A Setting of the schema.
    Setting(&'static SettingDescriptor),
    /// A Provider, whose row stands for its Enablement.
    Provider(Box<ListedProvider>),
    /// A line heading a group of Providers, which focus passes over.
    Heading(&'static str),
    /// A line beneath a Setting holding text, saying quietly where another
    /// Setting leaves it without effect, which focus passes over. It is there
    /// and blank where none does, so the rows hold still as that one changes.
    Note(TextSettingChoice),
    /// A way to add or update Providers, at the foot of the tab.
    Action(ProvidersAction),
    /// How this machine's software update stands, at the head of General,
    /// leading into `/update`.
    SoftwareUpdate,
}

impl PanelEntry {
    /// Whether focus may stand on it.
    fn focusable(&self) -> bool {
        !matches!(self, Self::Heading(_) | Self::Note(_))
    }

    /// Where this row's value is chosen, for a row that leads to such a
    /// surface at all. A Provider's row stands for its Enablement, which is
    /// cycled rather than chosen, so it leads nowhere.
    fn choice_surface(&self) -> Option<SettingChoiceSurface> {
        match self {
            Self::Setting(descriptor) => descriptor.chosen_at(),
            _ => None,
        }
    }

    /// What opening this row leads to: a Provider's row to what the Provider
    /// holds beyond its Enablement, where it holds anything, an action to its
    /// act, and any other row to the surface its value is chosen at, where it
    /// has one.
    fn opens(&self) -> RowOpens {
        match self {
            Self::Provider(provider) if !provider.own_items().is_empty() => {
                RowOpens::ProviderSettings
            }
            Self::Action(_) | Self::SoftwareUpdate => RowOpens::Act,
            Self::Setting(_) if self.choice_surface().is_some() => RowOpens::Choice,
            Self::Provider(_) | Self::Setting(_) | Self::Heading(_) | Self::Note(_) => {
                RowOpens::Nothing
            }
        }
    }

    /// What focus on this row stands on, by identity, on the Providers tab.
    fn anchor(&self) -> Option<Anchor> {
        match self {
            Self::Provider(provider) => Some(Anchor::Provider(provider.id().clone())),
            Self::Action(action) => Some(Anchor::Action(*action)),
            Self::Setting(_) | Self::Heading(_) | Self::Note(_) | Self::SoftwareUpdate => None,
        }
    }

    /// The key of the Setting an edit of this row acts on, where it acts on
    /// one.
    fn key(&self) -> Option<String> {
        match self {
            Self::Setting(descriptor) => Some(descriptor.key.to_owned()),
            Self::Provider(provider) => Some(provider.enablement_key()),
            Self::Heading(_) | Self::Note(_) | Self::Action(_) | Self::SoftwareUpdate => None,
        }
    }
}

/// What focus stands on, owned, for an edit to act on.
#[derive(Clone)]
enum Selected {
    Row(PanelEntry),
    Own(Box<ListedProvider>, OwnItem),
}

impl SettingsPanel {
    /// Opens the panel fresh every time: the first tab, its top row, and no
    /// complaint carried over from the last time the reader was here.
    pub(super) fn open(&mut self) {
        // How the software update stands is heard while the panel is closed,
        // and outlasts it.
        *self = Self {
            open: true,
            provider_place: ProviderPlace::fresh(),
            software_update: std::mem::take(&mut self.software_update),
            ..Self::default()
        };
        for place in &self.places {
            place.window.open();
        }
    }

    pub(super) fn close(&mut self) {
        *self = Self {
            software_update: std::mem::take(&mut self.software_update),
            ..Self::default()
        };
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the panel is showing Integrations, whose hosts the shared
    /// Integrations state holds rather than the panel's rows.
    pub(super) fn shows_integrations(&self) -> bool {
        self.open && self.tab == SettingsTab::Integrations
    }

    pub(super) fn show_remote_access(&mut self) {
        self.tab = SettingsTab::RemoteAccess;
    }

    /// Shows Integrations.
    pub(super) fn show_integrations(&mut self) {
        self.tab = SettingsTab::Integrations;
    }

    /// Whether the panel is showing the Providers tab, whose rows follow the
    /// Server's inventory and answer the keys that add Providers.
    pub(super) fn lists_providers(&self) -> bool {
        self.open && self.tab == SettingsTab::Providers
    }

    /// Whether the keys stand on the row heading General, which answers `c`
    /// by checking for an update.
    pub(super) fn software_update_focused(&self, inventory: &InventoryHold) -> bool {
        self.open
            && self.tab == SettingsTab::General
            && self.keys() == PanelKeys::Rows
            && matches!(
                self.selected(inventory),
                Some(Selected::Row(PanelEntry::SoftwareUpdate))
            )
    }

    /// Takes how the software update stands, for the row heading General.
    pub(super) fn hear_software_update(&mut self, row: SoftwareUpdateRow) {
        self.software_update = row;
    }

    /// Says what an act on a Provider came to, as an edit's failure is said.
    pub(super) fn say(&mut self, note: String) {
        self.error = None;
        self.note = Some(note);
    }

    pub(super) fn open_numeric_editor(
        &mut self,
        choice: NumericSettingChoice,
        settings: &EffectiveSettings,
    ) {
        self.numeric_editor = Some(NumericEditor {
            choice,
            input: choice.seed(settings),
            error: None,
        });
    }

    pub(super) fn numeric_editor(&self) -> Option<NumericEditorView<'_>> {
        self.numeric_editor
            .as_ref()
            .map(|editor| NumericEditorView {
                label: editor.choice.label(),
                input: &editor.input,
                error: editor.error,
            })
    }

    pub(super) fn numeric_editor_is_open(&self) -> bool {
        self.numeric_editor.is_some()
    }

    pub(super) fn insert_numeric_digit(&mut self, digit: NumericDigit) {
        let Some(editor) = &mut self.numeric_editor else {
            return;
        };
        editor.input.push(digit.as_char());
        editor.error = None;
    }

    pub(super) fn delete_numeric_backward(&mut self) {
        if let Some(editor) = &mut self.numeric_editor {
            editor.input.pop();
            editor.error = None;
        }
    }

    pub(super) fn apply_numeric_edit(&mut self) -> Option<SettingMutation> {
        let editor = self.numeric_editor.as_mut()?;
        match editor.choice.accept(&editor.input) {
            Ok(mutation) => {
                self.numeric_editor = None;
                Some(mutation)
            }
            Err(error) => {
                editor.error = Some(error);
                None
            }
        }
    }

    pub(super) fn cancel_numeric_edit(&mut self) {
        self.numeric_editor = None;
    }

    pub(super) fn open_list_editor(
        &mut self,
        choice: TextListSettingChoice,
        settings: &EffectiveSettings,
    ) {
        self.list_editor = Some(ListEditor::open(choice, settings));
    }

    /// Opens a list editor on `entries`, a list no Setting holds, whose
    /// entries the surface that opened it reads back and saves itself.
    pub(super) fn open_list_draft(
        &mut self,
        label: &'static str,
        placeholder: &'static str,
        entries: Vec<String>,
    ) {
        self.list_editor = Some(ListEditor::draft(label, placeholder, entries));
    }

    pub(super) fn list_editor(&self) -> Option<ListEditorView<'_>> {
        self.list_editor.as_ref().map(ListEditor::view)
    }

    pub(super) fn list_editor_is_open(&self) -> bool {
        self.list_editor.is_some()
    }

    /// The open list editor, for an edit of the draft it holds.
    pub(super) fn edit_list(&mut self) -> Option<&mut ListEditor> {
        self.list_editor.as_mut()
    }

    /// Saves the open list editor's draft as one mutation, closing it, or
    /// leaves it open saying which entry the Setting refuses.
    pub(super) fn save_list_edit(&mut self) -> Option<SettingMutation> {
        let mutation = self.list_editor.as_mut()?.save()?;
        self.list_editor = None;
        Some(mutation)
    }

    pub(super) fn cancel_list_edit(&mut self) {
        self.list_editor = None;
    }

    pub(super) fn open_text_editor(
        &mut self,
        choice: TextSettingChoice,
        settings: &EffectiveSettings,
    ) {
        self.text_editor = Some(TextEditor::open(choice, settings));
    }

    pub(super) fn text_editor(&self) -> Option<&TextEditor> {
        self.text_editor.as_ref()
    }

    /// The open text editor, for an edit of the draft it holds.
    pub(super) fn edit_text(&mut self) -> Option<&mut TextEditor> {
        self.text_editor.as_mut()
    }

    /// Saves the open text editor's draft as one mutation, closing it, or
    /// leaves it open saying why the Setting refuses it.
    pub(super) fn save_text_edit(&mut self) -> Option<SettingMutation> {
        let mutation = self.text_editor.as_mut()?.save()?;
        self.text_editor = None;
        Some(mutation)
    }

    pub(super) fn cancel_text_edit(&mut self) {
        self.text_editor = None;
    }

    /// Takes the reason an edit never landed, so the reader learns the Config
    /// Document did not change rather than watching a row silently refuse.
    pub(super) fn report_failure(&mut self, error: String) {
        self.note = None;
        self.error = Some(error);
    }

    pub(super) fn select_previous(&mut self, inventory: &InventoryHold) {
        self.move_selection(-1, inventory);
    }

    pub(super) fn select_next(&mut self, inventory: &InventoryHold) {
        self.move_selection(1, inventory);
    }

    pub(super) fn select_previous_tab(
        &mut self,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> AvailabilityRead {
        self.move_tab(-1, settings, inventory)
    }

    pub(super) fn select_next_tab(
        &mut self,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> AvailabilityRead {
        self.move_tab(1, settings, inventory)
    }

    /// The window over the rows of the tab being shown.
    pub(super) fn window(&self) -> &ListWindow {
        &self.places[self.tab.position()].window
    }

    /// The window a narrow panel lists the focused Provider's own Settings
    /// through.
    pub(super) fn provider_window(&self) -> &ListWindow {
        &self.provider_place.window
    }

    /// Which keys the panel answers to: its rows, or the focused Provider's
    /// own Settings once the reader has stepped in onto them.
    pub(super) fn keys(&self) -> PanelKeys {
        if self.open && self.tab == SettingsTab::Providers && self.provider_place.entered {
            PanelKeys::ProviderSettings
        } else if self.open && self.tab == SettingsTab::RemoteAccess {
            PanelKeys::RemoteAccess
        } else {
            PanelKeys::Rows
        }
    }

    /// Steps the keys back out of the focused Provider's own Settings onto the
    /// Providers, with focus on the Provider they stepped in from and the pane
    /// still picking out the Setting they left, so stepping in again lands
    /// where they were. A move like Up and Down, it takes the standing
    /// complaint away as they do; keys already on the rows stay there.
    pub(super) fn leave_provider(&mut self) {
        if self.keys() == PanelKeys::ProviderSettings {
            self.forget_said();
            self.provider_place.entered = false;
        }
    }

    /// Takes the geometry the frame just drew, which is the only account of the
    /// panel a pointer can be resolved against.
    pub(super) fn record_layout(&self, layout: PanelLayout) {
        self.layout.replace(layout);
    }

    /// Gives up the geometry a frame recorded. A frame that draws no panel —
    /// because none is open, or because the terminal came out too small for one
    /// — leaves nothing to point at, so a click cannot land on where the panel
    /// used to be.
    pub(super) fn forget_layout(&self) {
        self.record_layout(PanelLayout::default());
    }

    /// Moves the panel to whatever the reader pointed at: a tab label shows
    /// that tab, a row takes the focus — one of a Provider's own Settings
    /// taking the keys along with it — and a click on anything else — the
    /// headline, the rest of the pane beside the rows, the footer, the border,
    /// the screen the box is drawn over — changes nothing. A click never edits
    /// a Setting: the focused row is the one surface an edit runs through, so
    /// pointing at a row asks for the focus and never for the value.
    ///
    /// Like every other way into the panel, this does nothing at all while the
    /// panel is closed, so a click resolved somewhere the panel is not can
    /// neither move a focus the reader cannot see nor send Shaman off to consult
    /// the Providers.
    ///
    /// The pointer mints no semantic command of its own, because it introduces
    /// no behavior: showing a tab and focusing a row are what the tab and row
    /// keys already do, and a plugin reaches both through those. It only says
    /// which one, by position — and a position is this frame's to know rather
    /// than something a command could name, which is why the hit test ends
    /// here rather than in a subject a command could carry.
    pub(super) fn focus_at(
        &mut self,
        column: u16,
        row: u16,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> AvailabilityRead {
        if !self.open {
            return AvailabilityRead::None;
        }
        let hit = self.layout.borrow().hit(column, row);
        match hit {
            Some(PanelHit::Tab(tab)) => self.show_tab(tab, settings, inventory),
            Some(PanelHit::Row(row)) => {
                self.focus_row(row, inventory);
                AvailabilityRead::None
            }
            Some(PanelHit::ProviderSetting(row)) => {
                self.focus_provider_setting(row);
                AvailabilityRead::None
            }
            None => AvailabilityRead::None,
        }
    }

    /// Moves focus onto the row drawn under the pointer, as the keys would,
    /// answering whether it moved: one of the tab's rows, or one of the
    /// focused Provider's own Settings. A tab is no row, so passing over the
    /// tab bar shows no other tab; only pressing a tab does.
    pub(super) fn point_at(&mut self, column: u16, row: u16, inventory: &InventoryHold) -> bool {
        if !self.open {
            return false;
        }
        let hit = self.layout.borrow().hit(column, row);
        match hit {
            Some(PanelHit::Row(row)) => {
                if (self.places[self.tab.position()].focus == row && !self.provider_place.entered)
                    || !self
                        .entries(inventory)
                        .get(row)
                        .is_some_and(PanelEntry::focusable)
                {
                    return false;
                }
                self.focus_row(row, inventory);
                true
            }
            Some(PanelHit::ProviderSetting(row)) => {
                if self.provider_place.entered && self.provider_place.focus == row {
                    return false;
                }
                self.focus_provider_setting(row);
                true
            }
            Some(PanelHit::Tab(_)) | None => false,
        }
    }

    /// Notes the listing the read in force is waiting on, which is the one
    /// answer that may settle it.
    pub(super) fn await_listing(&mut self, request: ModelListRequest) {
        self.awaited_listing = Some(request);
    }

    /// Takes what the awaited listing found, for the Providers this panel asked
    /// about and no others: an answer naming a Provider nothing was read about
    /// — one the reader has turned off — changes nothing here, because a row
    /// may not claim what Shaman never looked for. A Provider the answer passes
    /// over has still been answered, badly, and says so rather than waiting on.
    pub(super) fn adopt_catalog(&mut self, request: &ModelListRequest, catalog: &ModelCatalog) {
        if self.awaited_listing.as_ref() != Some(request) {
            return;
        }
        for reading in &mut self.availability {
            let Some(found) = catalog
                .providers
                .iter()
                .find(|listed| listed.provider == reading.provider)
            else {
                reading.availability = RowAvailability::Failed;
                reading.words = Some(availability_words(&ProviderCatalogStatus::Failed {
                    message: UNANSWERED_PROVIDER.to_owned(),
                }));
                continue;
            };
            reading.availability = match &found.status {
                // A refresh the server armed is this read still running, so
                // the row keeps its Spinner until the settled answer lands.
                ProviderCatalogStatus::Refreshing => RowAvailability::Reading,
                ProviderCatalogStatus::Warning { .. } => RowAvailability::Warning,
                ProviderCatalogStatus::Unavailable { reason, .. } => {
                    RowAvailability::Unavailable { reason: *reason }
                }
                ProviderCatalogStatus::Failed { .. } | ProviderCatalogStatus::Unknown => {
                    RowAvailability::Failed
                }
                // A catalog still serving what it last read asks nothing of
                // the reader, whether or not the newest refresh went through.
                ProviderCatalogStatus::Fresh
                | ProviderCatalogStatus::Stale { .. }
                | ProviderCatalogStatus::Disabled => RowAvailability::Quiet,
            };
            reading.words = match reading.availability {
                RowAvailability::Quiet | RowAvailability::Reading => None,
                _ => Some(availability_words(&found.status)),
            };
        }
    }

    /// Takes the reason the awaited listing never came back. It was the one
    /// thing asked of every Provider at once, so its failure is every
    /// asked-about Provider's failure.
    pub(super) fn report_read_failure(&mut self, request: &ModelListRequest, error: &str) {
        if self.awaited_listing.as_ref() != Some(request) {
            return;
        }
        let words = availability_words(&ProviderCatalogStatus::Failed {
            message: error.to_owned(),
        });
        for reading in &mut self.availability {
            reading.availability = RowAvailability::Failed;
            reading.words = Some(words.clone());
        }
    }

    /// Whether a read or an act is still out on the tab showing it, which is
    /// what keeps the Spinner animating. A reader who has walked away from the
    /// Providers is watching nothing spin, whatever is still in flight for
    /// them.
    pub(super) fn is_reading(
        &self,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> bool {
        self.lists_providers()
            && (!self.acts.is_empty()
                || self.updates.any_running()
                || self.update_check.is_some()
                || listed_providers(inventory).iter().any(|provider| {
                    self.reading(provider, settings)
                        .is_some_and(|reading| reading.availability == RowAvailability::Reading)
                }))
    }

    /// Asks the Server to read the ACP Registry afresh and say which installs
    /// have updates, answering the request it is asked under; nothing while
    /// one is out already.
    pub(super) fn begin_update_check(&mut self) -> Option<ProviderRequest> {
        if !self.lists_providers() || self.update_check.is_some() {
            return None;
        }
        let request = ProviderRequest::new();
        self.update_check = Some(request);
        self.forget_said();
        Some(request)
    }

    /// Takes how the update check `request` came out, where it is the one
    /// asked from here, saying which installs have updates.
    pub(super) fn settle_update_check(
        &mut self,
        request: ProviderRequest,
        result: Result<bool, &ProviderFailure>,
        inventory: &InventoryHold,
    ) {
        if self.update_check != Some(request) {
            return;
        }
        self.update_check = None;
        match result {
            Ok(stale) => self.say(updates_check_summary(inventory.latest(), stale)),
            Err(failure) => self.report_failure(updates_check_failed_words(&failure.message)),
        }
    }

    /// Takes the catalog read `request` came to, where an update from a
    /// Provider's own items asked it: answers the update to ask now where
    /// nothing stands in the way, and else asks the reader — on the update's
    /// own item, where the keys still stand on that Provider — or says why it
    /// could not be read.
    pub(super) fn take_update_catalog(
        &mut self,
        request: ProviderRequest,
        result: Result<&RegistryCatalog, &ProviderFailure>,
        inventory: &InventoryHold,
    ) -> Option<RowOpened> {
        let (provider, step) = self.updates.take_catalog(
            request,
            result.map_err(|failure| failure.message.as_str()),
            ProviderRequest::new(),
        )?;
        match step {
            UpdateStep::Update(request) => Some(RowOpened::Act {
                request,
                provider,
                ask: ProviderAsk::Update { channel: None },
            }),
            // The question stands where the note did, and the keys step onto
            // the update, where Enter is the reader's word.
            UpdateStep::Asking => {
                self.note = None;
                if let Some(focused) = self
                    .focused_provider(inventory)
                    .filter(|focused| *focused.id() == provider)
                    && let Some(update) = focused
                        .own_items()
                        .iter()
                        .position(|item| *item == OwnItem::Act(ServerAct::Update))
                {
                    self.provider_place.entered = true;
                    self.provider_place.focus = update;
                    self.provider_place.window.reveal();
                }
                None
            }
            UpdateStep::Failed(words) => {
                let name = super::provider_management::provider_name(inventory.latest(), &provider);
                self.report_failure(format!("{name}: {words}"));
                None
            }
            UpdateStep::ReadCatalog(_) | UpdateStep::Nothing => None,
        }
    }

    /// Takes what the Server made of the act `request` on `provider`, where
    /// it was asked from here: a note of what it came to, or why it was
    /// refused, said inline — a Session at work on the Provider included.
    pub(super) fn settle_act(
        &mut self,
        request: ProviderRequest,
        result: &Result<ProviderManaged, ProviderFailure>,
        inventory: &InventoryHold,
    ) {
        let (provider, verb) = if let Some(provider) = self.updates.settle(request) {
            (provider, ServerAct::Update.verb())
        } else {
            let Some(place) = self.acts.iter().position(|act| act.request == request) else {
                return;
            };
            let act = self.acts.remove(place);
            (act.provider, act.act.verb())
        };
        let name = super::provider_management::provider_name(inventory.latest(), &provider);
        match result {
            Ok(ProviderManaged::Updated(update)) => {
                self.say(format!("{name}: {}", update_words(update)));
            }
            Ok(ProviderManaged::Uninstalled) => self.say(format!("Uninstalled {name}.")),
            Ok(ProviderManaged::Removed) => {
                self.say(format!("Removed your definition of {name}."));
            }
            Ok(_) => {}
            Err(failure) => self.report_failure(format!(
                "{name}: {}",
                act_failed_words(verb, &failure.message, failure.is_conflict())
            )),
        }
    }

    /// Everything the panel says about where focus stands beyond the rows, and
    /// nothing at all while it is closed. The Provider's condition is said
    /// whole here because a row has room only for its name.
    pub(super) fn focus<'a>(
        &'a self,
        settings: &EffectiveSettings,
        pinned: &[String],
        inventory: &'a InventoryHold,
    ) -> Option<PanelFocus<'a>> {
        let selected = self.selected(inventory)?;
        let provider = self.provider_focus(settings, pinned, inventory);
        let (subject, key) = self.subject_of(&selected, settings);
        let focused_provider = match &selected {
            Selected::Row(PanelEntry::Provider(listed)) => Some(&**listed),
            Selected::Own(listed, _) => Some(&**listed),
            Selected::Row(_) => None,
        };
        let speaks_for = match (&provider, focused_provider) {
            (Some(_), Some(listed)) => provider_diagnostic_keys(&listed.entry),
            _ => key.clone().into_iter().collect(),
        };
        let note = match (&self.armed, &selected) {
            (
                Some((armed, act)),
                Selected::Own(listed, OwnItem::Act(item @ ServerAct::Removal(kind))),
            ) if armed == listed.id() && act == item => {
                Some(Cow::Owned(listed.confirmation(*kind)))
            }
            // A question an update asks stands wherever the keys are on its
            // Provider, so it is never answered unseen.
            (_, Selected::Own(listed, _) | Selected::Row(PanelEntry::Provider(listed)))
                if self.updates.question(&listed.entry).is_some() =>
            {
                let again = if matches!(selected, Selected::Own(_, OwnItem::Act(ServerAct::Update)))
                {
                    "Press Enter again"
                } else {
                    "Choose its update again"
                };
                self.updates
                    .question(&listed.entry)
                    .map(|question| Cow::Owned(question.sentence(again)))
            }
            _ => self.note.as_deref().map(Cow::Borrowed),
        };
        // A Providers tab whose inventory could not be read says so rather
        // than quietly listing the Native Providers alone.
        let error = self.error.as_deref().map(Cow::Borrowed).or_else(|| {
            let failure = inventory.failure().filter(|_| self.lists_providers())?;
            Some(Cow::Owned(read_failed_words(
                &refusal_sentence(failure),
                inventory.latest().is_some(),
            )))
        });
        Some(PanelFocus {
            error,
            note,
            condition: self
                .selected_reading(settings, inventory)
                .and_then(|reading| {
                    let words = reading.words.as_ref()?;
                    Some(Condition {
                        headline: &words.headline,
                        detail: &words.detail,
                        failed: reading.availability == RowAvailability::Failed,
                    })
                }),
            subject,
            pinned: key.is_some_and(|key| pinned.contains(&key)),
            provider,
            speaks_for,
        })
    }

    /// What `selected` is as the headline names it, beside the key of the
    /// Setting an edit of it acts on.
    fn subject_of(
        &self,
        selected: &Selected,
        settings: &EffectiveSettings,
    ) -> (FocusSubject, Option<String>) {
        match selected {
            Selected::Row(PanelEntry::Setting(descriptor)) => (
                FocusSubject::Setting(descriptor),
                Some(descriptor.key.to_owned()),
            ),
            Selected::Row(PanelEntry::Provider(provider)) => {
                let key = provider.enablement_key();
                // A narrow panel's headline is all it has to say where an ACP
                // Provider runs from.
                let description = provider
                    .source_line()
                    .map_or_else(|| provider.enablement_description(), Cow::Owned);
                (
                    FocusSubject::Described {
                        title: provider.name().to_owned(),
                        key: provider.is_native().then(|| key.clone()),
                        description,
                    },
                    Some(key),
                )
            }
            Selected::Row(PanelEntry::Heading(heading)) => (
                FocusSubject::Described {
                    title: (*heading).to_owned(),
                    key: None,
                    description: Cow::Borrowed(*heading),
                },
                None,
            ),
            Selected::Row(PanelEntry::Note(text)) => (
                FocusSubject::Described {
                    title: text.label().to_owned(),
                    key: None,
                    description: Cow::Borrowed(text.inactive(settings).unwrap_or_default()),
                },
                None,
            ),
            Selected::Row(PanelEntry::SoftwareUpdate) => (
                FocusSubject::Described {
                    title: SOFTWARE_UPDATE.to_owned(),
                    key: None,
                    description: Cow::Owned(self.software_update.details.clone()),
                },
                None,
            ),
            Selected::Row(PanelEntry::Action(action)) => (
                FocusSubject::Described {
                    title: action.label().to_owned(),
                    key: None,
                    description: Cow::Borrowed(action.description()),
                },
                None,
            ),
            Selected::Own(provider, item) => (
                own_subject(provider, *item, settings),
                item.key(provider.id()),
            ),
        }
    }

    /// What the read in force found about the Provider focus stands on.
    fn selected_reading(
        &self,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> Option<&ProviderReading> {
        if !self.open {
            return None;
        }
        let entries = self.entries(inventory);
        let PanelEntry::Provider(provider) = entries.get(self.selected_row(&entries))? else {
            return None;
        };
        self.reading(provider, settings)
    }

    pub(super) fn title(&self, settings: &EffectiveSettings) -> String {
        if self.tab == SettingsTab::RemoteAccess {
            format!(
                " Settings · {} ",
                shaman_client_model::settings::local_machine_label(settings)
            )
        } else {
            " Settings ".into()
        }
    }

    /// The tab bar: every tab, always, with the one being shown marked as such.
    pub(super) fn tabs(&self) -> Vec<SettingsTabLabel> {
        SettingsTab::ALL
            .iter()
            .map(|tab| SettingsTabLabel {
                tab: *tab,
                title: tab.title(),
                active: *tab == self.tab,
            })
            .collect()
    }

    /// What an edit acts on: the focused row of an open panel, or the focused
    /// Provider's own item the keys have stepped in onto, and nothing at all
    /// while the panel is closed. Every edit runs through here, so a command
    /// invoked from somewhere the panel is not — a plugin, a click — cannot
    /// reach a Setting the reader never focused.
    fn selected(&self, inventory: &InventoryHold) -> Option<Selected> {
        if !self.open {
            return None;
        }
        let entries = self.entries(inventory);
        let entry = entries.get(self.selected_row(&entries))?.clone();
        match (self.keys(), entry) {
            (PanelKeys::ProviderSettings, PanelEntry::Provider(provider)) => {
                let items = provider.own_items();
                let item = *items.get(self.picked_row(items.len()))?;
                Some(Selected::Own(provider, item))
            }
            (_, entry) => Some(Selected::Row(entry)),
        }
    }

    /// The key of the Setting an edit acts on, where focus stands on one.
    #[cfg(test)]
    fn selected_key(&self, inventory: &InventoryHold) -> Option<String> {
        match self.selected(inventory)? {
            Selected::Row(entry) => entry.key(),
            Selected::Own(provider, item) => item.key(provider.id()),
        }
    }

    /// The active tab's rows, valued from the snapshot.
    pub(super) fn rows(
        &self,
        settings: &EffectiveSettings,
        pinned: &[String],
        inventory: &InventoryHold,
    ) -> Vec<SettingRow> {
        let entries = self.entries(inventory);
        let selected = self.selected_row(&entries);
        entries
            .iter()
            .enumerate()
            .map(|(index, entry)| self.row(entry, index == selected, settings, pinned))
            .collect()
    }

    /// The Provider focus stands on, for a panel showing the Providers, with
    /// its own further Settings and acts; none on any other tab.
    fn provider_focus(
        &self,
        settings: &EffectiveSettings,
        pinned: &[String],
        inventory: &InventoryHold,
    ) -> Option<ProviderFocus> {
        if !self.lists_providers() {
            return None;
        }
        let entries = self.entries(inventory);
        let entry = entries.get(self.selected_row(&entries))?;
        let PanelEntry::Provider(provider) = entry else {
            return None;
        };
        let items = provider.own_items();
        let picked = self.picked_row(items.len());
        Some(ProviderFocus {
            row: self.row(entry, true, settings, pinned),
            enablement: provider.enablement_key(),
            enabled: provider.enabled(settings),
            facts: provider.facts(),
            settings: items
                .iter()
                .enumerate()
                .map(|(index, item)| {
                    self.own_row(provider, *item, index == picked, settings, pinned)
                })
                .collect(),
            picked: items
                .get(picked)
                .map(|item| own_subject(provider, *item, settings)),
            holds_keys: self.keys() == PanelKeys::ProviderSettings,
        })
    }

    /// One row valued from the snapshot.
    fn row(
        &self,
        entry: &PanelEntry,
        selected: bool,
        settings: &EffectiveSettings,
        pinned: &[String],
    ) -> SettingRow {
        let (label, provider, value, availability) = match entry {
            PanelEntry::Provider(listed) if listed.enabled(settings) => (
                listed.name().to_owned(),
                Some((listed.id().clone(), Some(listed.entry.kind))),
                RowValue::ProviderEnabled,
                self.reading(listed, settings)
                    .map_or(RowAvailability::Quiet, |reading| {
                        reading.availability.clone()
                    }),
            ),
            // A Provider the reader turned off is one Shaman leaves entirely
            // alone, so its row reports that choice and never a condition
            // nothing looked for.
            PanelEntry::Provider(listed) => (
                listed.name().to_owned(),
                Some((listed.id().clone(), Some(listed.entry.kind))),
                RowValue::ProviderDisabled,
                RowAvailability::Quiet,
            ),
            // A Setting that can put no words to what it holds is a schema
            // that fell behind its own types, not a reason to refuse the
            // reader the rest of the panel.
            PanelEntry::Setting(descriptor) => (
                descriptor.label.to_owned(),
                None,
                RowValue::Choice(
                    descriptor
                        .spelling(settings)
                        .unwrap_or(Cow::Borrowed(UNNAMED_VALUE)),
                ),
                RowAvailability::Quiet,
            ),
            PanelEntry::Heading(heading) => (
                (*heading).to_owned(),
                None,
                RowValue::Heading,
                RowAvailability::Quiet,
            ),
            PanelEntry::Note(text) => (
                text.inactive(settings).unwrap_or_default().to_owned(),
                None,
                RowValue::Note,
                RowAvailability::Quiet,
            ),
            PanelEntry::SoftwareUpdate => (
                SOFTWARE_UPDATE.to_owned(),
                None,
                RowValue::Choice(Cow::Owned(self.software_update.status.clone())),
                RowAvailability::Quiet,
            ),
            PanelEntry::Action(action) => (
                action.label().to_owned(),
                None,
                RowValue::Act(""),
                if *action == ProvidersAction::CheckForUpdates && self.update_check.is_some() {
                    RowAvailability::Reading
                } else {
                    RowAvailability::Quiet
                },
            ),
        };
        SettingRow {
            label,
            provider,
            value,
            pinned: entry.key().is_some_and(|key| pinned.contains(&key)),
            selected,
            opens: entry.opens(),
            availability,
        }
    }

    /// One of a Provider's own items as a row, valued from the snapshot.
    fn own_row(
        &self,
        provider: &ListedProvider,
        item: OwnItem,
        selected: bool,
        settings: &EffectiveSettings,
        pinned: &[String],
    ) -> SettingRow {
        match item {
            OwnItem::Setting(descriptor) => {
                let mut row =
                    self.row(&PanelEntry::Setting(descriptor), selected, settings, pinned);
                row.selected = selected;
                row
            }
            OwnItem::AcpPermissions => SettingRow {
                label: AcpProviderSetting::Permissions
                    .descriptor()
                    .label
                    .to_owned(),
                provider: None,
                value: RowValue::Choice(Cow::Borrowed(
                    settings.acp_permissions(provider.id()).as_wire_value(),
                )),
                pinned: settings
                    .acp_provider(provider.id())
                    .is_some_and(|pinned| pinned.permissions.is_some()),
                selected,
                opens: RowOpens::Nothing,
                availability: RowAvailability::Quiet,
            },
            OwnItem::Enable | OwnItem::Act(_) | OwnItem::Edit | OwnItem::Recheck => {
                let id = provider.id();
                let busy = match item {
                    OwnItem::Act(ServerAct::Update) => self.updates.is_running(id),
                    OwnItem::Act(act) => self
                        .acts
                        .iter()
                        .any(|pending| pending.provider == *id && pending.act == act),
                    _ => false,
                };
                let armed = match item {
                    OwnItem::Act(ServerAct::Update) => {
                        self.updates.question(&provider.entry).is_some()
                    }
                    OwnItem::Act(act) => self.armed.as_ref() == Some(&(id.clone(), act)),
                    _ => false,
                };
                SettingRow {
                    label: own_label(provider, item),
                    provider: None,
                    value: RowValue::Act(if armed { CONFIRM } else { "" }),
                    pinned: false,
                    selected,
                    opens: RowOpens::Act,
                    availability: if busy {
                        RowAvailability::Reading
                    } else {
                        RowAvailability::Quiet
                    },
                }
            }
        }
    }

    /// Opens what focus stands on. A Provider stands for what it holds beyond
    /// its Enablement, so opening it steps the keys in onto that; a Setting
    /// whose value is chosen rather than cycled stands for the surface that
    /// chooses it; an act stands for doing it, asked twice where it cannot be
    /// taken back. Anything standing for none of these is left exactly as it
    /// was.
    ///
    /// Like an edit, this reaches a row only through the focus, so a command
    /// arriving while the panel is closed opens nothing.
    pub(super) fn open_row(&mut self, inventory: &InventoryHold) -> Option<RowOpened> {
        // The complaint is cleared only once the key has something to do, so
        // a row Enter passes over does not quietly take away the complaint the
        // reader is reading.
        match self.selected(inventory)? {
            Selected::Row(entry) => match entry.opens() {
                // Enter never edits a value, save `updates.mode`'s, which is
                // cycled by Enter as by Space beneath the row leading into
                // `/update`, as its prototype has it.
                RowOpens::Nothing => match entry {
                    PanelEntry::Setting(descriptor) if descriptor.key == keys::UPDATES_MODE => {
                        Some(RowOpened::Cycle)
                    }
                    _ => None,
                },
                RowOpens::Choice => {
                    self.forget_said();
                    entry.choice_surface().map(RowOpened::Choice)
                }
                RowOpens::ProviderSettings => {
                    self.forget_said();
                    self.provider_place.entered = true;
                    self.provider_place.window.reveal();
                    None
                }
                RowOpens::Act => match entry {
                    PanelEntry::Action(action) => {
                        self.forget_said();
                        Some(RowOpened::Providers(action))
                    }
                    PanelEntry::SoftwareUpdate => Some(RowOpened::SoftwareUpdate),
                    _ => None,
                },
            },
            Selected::Own(_, OwnItem::Setting(descriptor)) => {
                let surface = descriptor.chosen_at()?;
                self.forget_said();
                Some(RowOpened::Choice(surface))
            }
            Selected::Own(_, OwnItem::AcpPermissions) => None,
            Selected::Own(provider, OwnItem::Enable) => {
                self.forget_said();
                enablement_change(&provider.entry, true).map(RowOpened::Enable)
            }
            Selected::Own(provider, OwnItem::Edit) => {
                self.forget_said();
                let definition = provider.entry.manual.clone()?;
                Some(RowOpened::Edit {
                    provider: provider.id().clone(),
                    definition,
                })
            }
            Selected::Own(_, OwnItem::Recheck) => {
                self.forget_said();
                Some(RowOpened::Recheck)
            }
            Selected::Own(provider, OwnItem::Act(act)) => self.act(&provider, act),
        }
    }

    /// Does `act` on `provider`, or asks for it to be confirmed first where
    /// it cannot be taken back and was not asked already. An act already out
    /// on the Provider is not asked again.
    fn act(&mut self, provider: &ListedProvider, act: ServerAct) -> Option<RowOpened> {
        if act == ServerAct::Update {
            return self.update(provider);
        }
        let id = provider.id();
        if self
            .acts
            .iter()
            .any(|pending| pending.provider == *id && pending.act == act)
        {
            return None;
        }
        self.error = None;
        self.note = None;
        if act.asks_twice() && self.armed.as_ref() != Some(&(id.clone(), act)) {
            self.armed = Some((id.clone(), act));
            return None;
        }
        self.armed = None;
        let request = ProviderRequest::new();
        self.acts.push(PendingAct {
            request,
            provider: id.clone(),
            act,
        });
        self.note = Some(act.doing(provider.name()));
        Some(RowOpened::Act {
            request,
            provider: id.clone(),
            ask: act.ask(),
        })
    }

    /// Updates `provider` where it is offered an update: reads the ACP
    /// Registry's catalog first, or, where the reader is being asked about
    /// it, takes asking again as their word. An update already under way is
    /// not asked again.
    fn update(&mut self, provider: &ListedProvider) -> Option<RowOpened> {
        let id = provider.id().clone();
        let opened = match self.updates.press(&provider.entry, ProviderRequest::new()) {
            UpdateStep::ReadCatalog(request) => RowOpened::ReadRegistry(request),
            UpdateStep::Update(request) => RowOpened::Act {
                request,
                provider: id,
                ask: ProviderAsk::Update { channel: None },
            },
            UpdateStep::Asking | UpdateStep::Failed(_) | UpdateStep::Nothing => return None,
        };
        self.error = None;
        self.armed = None;
        self.note = Some(ServerAct::Update.doing(provider.name()));
        Some(opened)
    }

    /// The Provider focus stands on, on its row or among its own items.
    fn focused_provider(&self, inventory: &InventoryHold) -> Option<ListedProvider> {
        match self.selected(inventory)? {
            Selected::Row(PanelEntry::Provider(provider)) | Selected::Own(provider, _) => {
                Some(*provider)
            }
            Selected::Row(_) => None,
        }
    }

    /// Updates the Provider focus stands on, where it is offered an update,
    /// as its own Update item does.
    pub(super) fn update_focused(&mut self, inventory: &InventoryHold) -> Option<RowOpened> {
        let provider = self.focused_provider(inventory)?;
        self.update(&provider)
    }

    /// Takes back every question an update asks about a version the
    /// inventory no longer offers.
    pub(super) fn forget_withdrawn_updates(&mut self, inventory: &InventoryHold) {
        if let Some(inventory) = inventory.latest() {
            self.updates.forget_withdrawn(inventory);
        }
    }

    /// Takes back the question updating the Provider focus stands on asks.
    pub(super) fn cancel_update(&mut self, inventory: &InventoryHold) {
        if let Some(provider) = self.focused_provider(inventory) {
            self.updates.cancel(provider.id());
        }
    }

    /// Moves the focused Setting one choice on from the value in force,
    /// wrapping past the last, and pins where it lands. On a Provider's row
    /// that Setting is its Enablement, so the same key that changes a value
    /// turns a Provider on or off — a Provider found on this machine among
    /// them, which turning on promotes among the Providers set up. The step is
    /// measured against the snapshot rather than anything staged, because a
    /// Setting is not a transaction: each press is a whole edit that the
    /// server answers with the snapshot the next press steps from.
    pub(super) fn cycle(
        &mut self,
        settings: &EffectiveSettings,
        offers_machines: bool,
        inventory: &InventoryHold,
    ) -> Option<SettingMutation> {
        self.forget_said();
        match self.selected(inventory)? {
            Selected::Row(PanelEntry::Setting(descriptor))
            | Selected::Own(_, OwnItem::Setting(descriptor)) => Some(
                descriptor
                    .next_choice(settings, offers_machines)?
                    .mutation(),
            ),
            Selected::Row(PanelEntry::Provider(provider)) => provider.toggle(settings),
            Selected::Own(provider, OwnItem::Enable) => enablement_change(&provider.entry, true),
            Selected::Own(provider, OwnItem::AcpPermissions) => Some(acp_permissions_change(
                provider.id(),
                next_acp_permissions(settings.acp_permissions(provider.id())),
            )),
            Selected::Row(
                PanelEntry::Heading(_)
                | PanelEntry::Note(_)
                | PanelEntry::Action(_)
                | PanelEntry::SoftwareUpdate,
            )
            | Selected::Own(_, OwnItem::Act(_) | OwnItem::Edit | OwnItem::Recheck) => None,
        }
    }

    /// Turns the Provider focus stands on on or off, as Space on its row
    /// does, wherever among its own items the keys stand; nothing where focus
    /// stands on no Provider.
    pub(super) fn toggle_provider(
        &mut self,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> Option<SettingMutation> {
        let provider = match self.selected(inventory)? {
            Selected::Row(PanelEntry::Provider(provider)) | Selected::Own(provider, _) => provider,
            Selected::Row(_) => return None,
        };
        self.forget_said();
        provider.toggle(settings)
    }

    /// Takes the focused Setting's pin out of the Config Document. The reset
    /// goes out whether or not the panel believes the Setting is pinned: the
    /// file is the server's to know, and a reset that second-guessed a stale
    /// pin list would silently refuse the one thing the reader asked for. An
    /// unset of something never pinned leaves the document untouched anyway.
    pub(super) fn reset(&mut self, inventory: &InventoryHold) -> Option<SettingMutation> {
        self.forget_said();
        match self.selected(inventory)? {
            Selected::Row(PanelEntry::Setting(descriptor))
            | Selected::Own(_, OwnItem::Setting(descriptor)) => Some(descriptor.reset.clone()),
            Selected::Row(PanelEntry::Provider(provider))
            | Selected::Own(provider, OwnItem::Enable) => provider.reset_enablement(),
            Selected::Own(provider, OwnItem::AcpPermissions) => {
                Some(acp_permissions_reset(provider.id()))
            }
            Selected::Row(
                PanelEntry::Heading(_)
                | PanelEntry::Note(_)
                | PanelEntry::Action(_)
                | PanelEntry::SoftwareUpdate,
            )
            | Selected::Own(_, OwnItem::Act(_) | OwnItem::Edit | OwnItem::Recheck) => None,
        }
    }

    /// The rows of the tab being shown. A tab presenting Settings alone is the
    /// schema filtered to its group and to the Settings offered a TUI;
    /// Providers is built from the inventory, the Native Providers holding
    /// their places whatever the reader has done to them, the ways to add more
    /// at its foot.
    fn entries(&self, inventory: &InventoryHold) -> Vec<PanelEntry> {
        let tab = self.tab;
        match tab {
            SettingsTab::General
            | SettingsTab::Appearance
            | SettingsTab::Transcript
            | SettingsTab::Integrations
            | SettingsTab::SourceControl
            | SettingsTab::Orchestration
            | SettingsTab::RemoteAccess
            | SettingsTab::Experimental => {
                let offered = group_descriptors(SCHEMA, tab.group(), ClientKind::Tui, &[]);
                if tab != SettingsTab::General {
                    return offered
                        .into_iter()
                        .flat_map(|descriptor| {
                            let note = match descriptor.chosen_at() {
                                Some(SettingChoiceSurface::Text(text)) => {
                                    Some(PanelEntry::Note(text))
                                }
                                _ => None,
                            };
                            std::iter::once(PanelEntry::Setting(descriptor)).chain(note)
                        })
                        .collect();
                }
                // General is headed by how the software update stands, with
                // `updates.mode` directly beneath it and the rest after.
                let (updates, rest): (Vec<_>, Vec<_>) = offered
                    .into_iter()
                    .partition(|descriptor| descriptor.key == keys::UPDATES_MODE);
                std::iter::once(PanelEntry::SoftwareUpdate)
                    .chain(updates.into_iter().map(PanelEntry::Setting))
                    .chain(rest.into_iter().map(PanelEntry::Setting))
                    .collect()
            }
            SettingsTab::Providers => {
                let listed = listed_providers(inventory);
                let headed = listed
                    .iter()
                    .any(|provider| provider.group == ProviderGroup::Detected);
                let mut entries = Vec::new();
                let mut group_in_force = None;
                for provider in listed {
                    let group = provider.group;
                    // The groups are headed only where there is more than one.
                    if headed && group_in_force != Some(group) {
                        entries.push(PanelEntry::Heading(group.heading()));
                        group_in_force = Some(group);
                    }
                    entries.push(PanelEntry::Provider(Box::new(provider)));
                }
                entries.extend(ProvidersAction::ALL.map(PanelEntry::Action));
                entries
            }
        }
    }

    /// Where the focus sits on the tab being shown, held inside `entries`.
    /// The focus is clamped where it is read rather than only where it is
    /// moved, so a listing that ever grows shorter under it lands the reader on
    /// its last row instead of on nothing at all; and a heading is passed over
    /// to the row beneath it.
    fn selected_row(&self, entries: &[PanelEntry]) -> usize {
        let place = &self.places[self.tab.position()];
        if let Some(anchored) = place.anchor.as_ref().and_then(|anchor| {
            entries
                .iter()
                .position(|entry| entry.anchor().as_ref() == Some(anchor))
        }) {
            return anchored;
        }
        let focus = place.focus.min(entries.len().saturating_sub(1));
        (focus..entries.len())
            .chain((0..focus).rev())
            .find(|index| entries[*index].focusable())
            .unwrap_or(focus)
    }

    /// Which of the focused Provider's `rows` own items the pane picks out,
    /// clamped as [`Self::selected_row`] clamps.
    fn picked_row(&self, rows: usize) -> usize {
        self.provider_place.focus.min(rows.saturating_sub(1))
    }

    /// The focused Provider's own items, and none where focus stands on no
    /// Provider.
    fn focused_own_items(&self, inventory: &InventoryHold) -> Vec<OwnItem> {
        if self.tab != SettingsTab::Providers {
            return Vec::new();
        }
        let entries = self.entries(inventory);
        match entries.get(self.selected_row(&entries)) {
            Some(PanelEntry::Provider(provider)) => provider.own_items(),
            _ => Vec::new(),
        }
    }

    /// Takes away whatever the panel said of the last edit or act, and any
    /// act asked once, as every move does.
    fn forget_said(&mut self) {
        self.error = None;
        self.note = None;
        self.armed = None;
        self.updates.cancel_all();
    }

    /// Walks focus through whichever list holds the keys, wrapping at either
    /// end and passing over headings: the tab's rows, or the focused
    /// Provider's own items, which the keys never walk out of — stepping out
    /// is a key of its own. Walking off one Provider onto another starts the
    /// next one's afresh.
    fn move_selection(&mut self, distance: isize, inventory: &InventoryHold) {
        self.forget_said();
        let step = |focus: usize, rows: usize| {
            (focus as isize + distance).rem_euclid(rows as isize) as usize
        };
        if self.keys() == PanelKeys::ProviderSettings {
            let rows = self.focused_own_items(inventory).len();
            if rows > 0 {
                let place = &mut self.provider_place;
                place.focus = step(place.focus, rows);
                place.window.reveal();
            }
            return;
        }
        let entries = self.entries(inventory);
        let rows = entries.len();
        if !entries.iter().any(PanelEntry::focusable) {
            return;
        }
        let before = self.selected_row(&entries);
        let mut focus = step(before, rows);
        while !entries[focus].focusable() {
            focus = step(focus, rows);
        }
        let place = &mut self.places[self.tab.position()];
        place.focus = focus;
        place.anchor = entries[focus].anchor();
        place.window.reveal();
        if self.tab == SettingsTab::Providers && focus != before {
            self.provider_place = ProviderPlace::fresh();
        }
    }

    /// Walks the tab bar, wrapping at either end so neither is a dead end. The
    /// tab arrived at is where the reader left it, not its top row. A closed
    /// panel walks nowhere: a command invoked from somewhere the panel is not
    /// must not send Shaman off to consult the Providers.
    fn move_tab(
        &mut self,
        distance: isize,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> AvailabilityRead {
        if !self.open {
            return AvailabilityRead::None;
        }
        let position = (self.tab.position() as isize + distance)
            .rem_euclid(SettingsTab::ALL.len() as isize) as usize;
        self.show_tab(SettingsTab::ALL[position], settings, inventory)
    }

    /// Shows one tab, however the reader asked for it. Asking for the tab that
    /// presents the Providers themselves re-reads their Availability, which is
    /// what turning to that surface means — including from the reader already
    /// on it, because pointing at the Providers is asking Shaman to consult them,
    /// and that gesture is how a reader who has just signed in outside Shaman
    /// watches the row come good. Walking the bar never lands on the tab in
    /// view, so only a pointer can ask this.
    ///
    /// The keys come back out of a Provider's own Settings when the reader
    /// leaves the Providers, so whatever brings them back meets the list.
    fn show_tab(
        &mut self,
        tab: SettingsTab,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> AvailabilityRead {
        self.forget_said();
        if tab != self.tab {
            self.provider_place.entered = false;
        }
        self.tab = tab;
        if self.tab != SettingsTab::Providers {
            return AvailabilityRead::None;
        }
        self.begin_availability_read(settings, inventory);
        AvailabilityRead::Begun
    }

    /// Re-reads every enabled Provider's Availability, as re-checking one
    /// asks, for the caller to send the listing it begins.
    pub(super) fn recheck(
        &mut self,
        settings: &EffectiveSettings,
        inventory: &InventoryHold,
    ) -> AvailabilityRead {
        if !self.lists_providers() {
            return AvailabilityRead::None;
        }
        self.begin_availability_read(settings, inventory);
        AvailabilityRead::Begun
    }

    /// Focuses one row of the tab being shown, which is a move like Up and Down
    /// and takes the standing complaint away as they do. It is the rows the
    /// reader pointed at, so the keys go to them, out of any Provider's own
    /// Settings; and a Provider other than the one focused starts its
    /// Settings afresh, as walking onto it would. A heading takes no focus.
    fn focus_row(&mut self, row: usize, inventory: &InventoryHold) {
        let entries = self.entries(inventory);
        if !entries.get(row).is_some_and(PanelEntry::focusable) {
            return;
        }
        self.forget_said();
        let before = self.selected_row(&entries);
        let place = &mut self.places[self.tab.position()];
        place.focus = row;
        place.anchor = entries[row].anchor();
        self.provider_place.entered = false;
        if self.tab == SettingsTab::Providers && row != before {
            self.provider_place = ProviderPlace::fresh();
        }
    }

    /// Focuses one of the focused Provider's own Settings, stepping the keys
    /// in onto them as Enter would, with the Setting pointed at picked out.
    fn focus_provider_setting(&mut self, row: usize) {
        self.forget_said();
        self.provider_place.entered = true;
        self.provider_place.focus = row;
    }

    /// Puts every Provider that is about to be asked about back to waiting.
    /// Only the ones the reader has left on: a disabled Provider is one Shaman
    /// leaves entirely alone, so nothing is asked on its behalf and its row has
    /// nothing to wait for.
    fn begin_availability_read(&mut self, settings: &EffectiveSettings, inventory: &InventoryHold) {
        self.availability = listed_providers(inventory)
            .into_iter()
            .filter(|provider| provider.enabled(settings))
            .map(|provider| ProviderReading {
                provider: provider.entry.id,
                availability: RowAvailability::Reading,
                words: None,
            })
            .collect();
    }

    /// What the read in force found about one Provider, and nothing at all
    /// about one the reader has turned off since. Enablement decides who is
    /// asked, so it decides who may be reported on — and it decides here once,
    /// so a row and the headline above it can never disagree about whether a
    /// Provider has anything to say.
    fn reading(
        &self,
        provider: &ListedProvider,
        settings: &EffectiveSettings,
    ) -> Option<&ProviderReading> {
        if !provider.enabled(settings) {
            return None;
        }
        self.availability
            .iter()
            .find(|reading| reading.provider == *provider.id())
    }
}

/// What one of `provider`'s own items that is no Setting is called on its
/// row.
fn own_label(provider: &ListedProvider, item: OwnItem) -> String {
    let update = provider
        .entry
        .registry
        .as_ref()
        .and_then(|install| install.update_available.as_ref());
    match item {
        OwnItem::Setting(descriptor) => descriptor.label.to_owned(),
        OwnItem::Enable => "Enable".to_owned(),
        OwnItem::AcpPermissions => AcpProviderSetting::Permissions
            .descriptor()
            .label
            .to_owned(),
        OwnItem::Act(ServerAct::Update) => update.map_or_else(
            || "Update".to_owned(),
            |version| format!("Update to v{version}"),
        ),
        OwnItem::Act(ServerAct::Removal(kind)) => kind.action().to_owned(),
        OwnItem::Edit => EDIT_DEFINITION.to_owned(),
        OwnItem::Recheck => "Re-check availability".to_owned(),
    }
}

/// What one of `provider`'s own items is, as the pane and headline name it.
fn own_subject(
    provider: &ListedProvider,
    item: OwnItem,
    settings: &EffectiveSettings,
) -> FocusSubject {
    let described = |description: &'static str| FocusSubject::Described {
        title: own_label(provider, item),
        key: item.key(provider.id()),
        description: Cow::Borrowed(description),
    };
    match item {
        OwnItem::Setting(descriptor) => FocusSubject::Setting(descriptor),
        OwnItem::AcpPermissions => {
            let setting = AcpProviderSetting::Permissions.descriptor();
            FocusSubject::Described {
                title: setting.label.to_owned(),
                key: item.key(provider.id()),
                description: Cow::Owned(format!(
                    "{} · {} now; ask, dontAsk or allowAll",
                    setting.description,
                    settings.acp_permissions(provider.id()).as_wire_value()
                )),
            }
        }
        OwnItem::Enable => described(
            "Turn on this provider Shaman found on this machine, so it starts it and offers its \
             models",
        ),
        OwnItem::Act(ServerAct::Update) => described(
            "Install what the ACP registry offers now beside the version in use, through the \
             same channel",
        ),
        OwnItem::Act(ServerAct::Removal(RemovalKind::Uninstall)) => described(
            "Delete what was installed from the ACP registry. Past sessions that used it stay \
             readable.",
        ),
        OwnItem::Act(ServerAct::Removal(RemovalKind::Remove)) => described(
            "Take your definition out of the config document. Past sessions that used it stay \
             readable.",
        ),
        OwnItem::Edit => described("Edit the command, arguments and environment that start it"),
        OwnItem::Recheck => described("Ask every enabled provider afresh whether it is available"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;
    use crate::protocol::{AcpProviderPin, NATIVE_PROVIDER_IDS, ProviderInventory};

    /// No inventory heard, as before a Server has been asked.
    static EMPTY: LazyLock<InventoryHold> = LazyLock::new(InventoryHold::default);

    /// A Setting reaches the reader only through the tab its group maps to, so
    /// a group no tab lists is a Setting that has silently left the panel. The
    /// second half is what makes this bite: a tab must list the group it claims
    /// and nothing else, so a Setting cannot surface under a heading that does
    /// not describe it.
    #[test]
    fn every_setting_declares_a_group_some_tab_lists() {
        for descriptor in SCHEMA {
            assert!(
                SettingsTab::ALL
                    .iter()
                    .any(|tab| tab.group() == descriptor.group),
                "{} declares a group no settings panel tab lists",
                descriptor.key
            );
        }
        for tab in SettingsTab::ALL {
            let panel = SettingsPanel {
                open: true,
                tab: *tab,
                ..SettingsPanel::default()
            };
            for entry in panel.entries(&EMPTY) {
                let PanelEntry::Setting(descriptor) = entry else {
                    continue;
                };
                assert_eq!(
                    descriptor.group,
                    tab.group(),
                    "the {} tab lists {}, which declares another group",
                    tab.title(),
                    descriptor.key
                );
            }
        }
    }

    /// A panel open on the Providers tab, focused on its first Provider.
    fn on_the_providers() -> SettingsPanel {
        let mut panel = SettingsPanel::default();
        panel.open();
        let _ = panel.show_tab(
            SettingsTab::Providers,
            &EffectiveSettings::default(),
            &EMPTY,
        );
        panel
    }

    /// The key of the Setting an edit would act on, which is how these tests
    /// read where the keys stand.
    fn editing(panel: &SettingsPanel) -> String {
        panel
            .selected_key(&EMPTY)
            .expect("an open panel always has a setting an edit would act on")
    }

    /// A Provider-scoped Setting reaches the reader as the Provider's own row
    /// or among the Settings stepped into from it, and the two must not
    /// overlap: one keyed on no built-in Provider would have left the panel
    /// silently, and an Enablement repeated among the Provider's own Settings
    /// would give the reader two rows for one value.
    #[test]
    fn every_provider_setting_is_reached_exactly_once_from_the_providers() {
        let mut panel = on_the_providers();
        let mut keys = Vec::new();
        for _ in NATIVE_PROVIDER_IDS {
            keys.push(editing(&panel));
            let further = panel
                .provider_focus(&EffectiveSettings::default(), &[], &EMPTY)
                .expect("every row of the providers tab is a provider")
                .settings
                .len();
            let _ = panel.open_row(&EMPTY);
            if panel.keys() == PanelKeys::ProviderSettings {
                for _ in 0..further {
                    keys.push(editing(&panel));
                    panel.select_next(&EMPTY);
                }
                panel.leave_provider();
            }
            panel.select_next(&EMPTY);
        }
        for descriptor in SCHEMA
            .iter()
            .filter(|descriptor| descriptor.group == SettingGroup::Providers)
        {
            assert_eq!(
                keys.iter().filter(|key| *key == descriptor.key).count(),
                1,
                "{} is not reached exactly once from the providers tab: {keys:?}",
                descriptor.key
            );
        }
    }

    /// With no inventory heard, the Providers tab lists one row per Native
    /// Provider and the ways to add more beneath them: a Provider's own
    /// Settings are stepped into, never listed among them.
    #[test]
    fn the_providers_tab_lists_one_row_per_native_provider_in_order_then_its_actions() {
        let panel = on_the_providers();
        let rows = panel.rows(&EffectiveSettings::default(), &[], &EMPTY);
        assert_eq!(
            rows.iter()
                .map(|row| row
                    .provider
                    .as_ref()
                    .map_or_else(|| row.label.clone(), |(id, _)| id.as_str().to_owned()))
                .collect::<Vec<_>>(),
            [
                "codex",
                "copilot",
                "claude",
                "Browse ACP registry…",
                "Add manual ACP provider…",
                "Check for updates"
            ],
        );
    }

    /// Enter steps the keys from a Provider's row onto its own Settings, where
    /// they walk and wrap without ever leaving them; stepping out puts them
    /// back on the Provider, and stepping in again lands where they left.
    #[test]
    fn the_keys_step_into_a_providers_settings_walk_them_and_step_back_out() {
        let mut panel = on_the_providers();
        assert_eq!(panel.keys(), PanelKeys::Rows);
        assert_eq!(editing(&panel), "provider.codex.enabled");

        assert!(
            panel.open_row(&EMPTY).is_none(),
            "stepping in shows no surface"
        );
        assert_eq!(panel.keys(), PanelKeys::ProviderSettings);
        assert_eq!(editing(&panel), "provider.codex.reasoningSummary");
        panel.select_next(&EMPTY);
        assert_eq!(editing(&panel), "provider.codex.approvalPolicy");
        panel.select_previous(&EMPTY);
        panel.select_previous(&EMPTY);
        assert_eq!(
            editing(&panel),
            "provider.codex.sandboxMode",
            "walking off the first wraps to the last of the provider's own"
        );
        panel.select_next(&EMPTY);
        assert_eq!(
            editing(&panel),
            "provider.codex.reasoningSummary",
            "and off the last back to the first, never onto another provider"
        );
        panel.select_next(&EMPTY);

        panel.leave_provider();
        assert_eq!(panel.keys(), PanelKeys::Rows);
        assert_eq!(
            editing(&panel),
            "provider.codex.enabled",
            "stepping out lands on the provider stepped in from"
        );
        assert_eq!(
            panel
                .provider_focus(&EffectiveSettings::default(), &[], &EMPTY)
                .and_then(|focus| focus.picked)
                .map(|picked| match picked {
                    FocusSubject::Setting(descriptor) => descriptor.key,
                    FocusSubject::Described { .. } => "",
                }),
            Some("provider.codex.approvalPolicy"),
            "with the setting left still picked out"
        );
        let _ = panel.open_row(&EMPTY);
        assert_eq!(
            editing(&panel),
            "provider.codex.approvalPolicy",
            "so stepping in again lands where the reader was"
        );
    }

    /// The place among a Provider's Settings belongs to that Provider: moving
    /// focus to another one starts its Settings at the first.
    #[test]
    fn another_provider_starts_its_own_settings_at_the_first() {
        let mut panel = on_the_providers();
        let _ = panel.open_row(&EMPTY);
        panel.select_next(&EMPTY);
        panel.leave_provider();

        panel.select_next(&EMPTY);
        assert_eq!(editing(&panel), "provider.copilot.enabled");
        let _ = panel.open_row(&EMPTY);
        assert_eq!(editing(&panel), "provider.copilot.permissions");
        panel.leave_provider();

        panel.select_previous(&EMPTY);
        let _ = panel.open_row(&EMPTY);
        assert_eq!(
            editing(&panel),
            "provider.codex.reasoningSummary",
            "and coming back to the first provider starts it afresh too"
        );
    }

    /// Where the keys stand is view state: closing the panel forgets it, and so
    /// does leaving the Providers for another tab.
    #[test]
    fn the_keys_come_back_to_the_providers_on_close_and_on_leaving_the_tab() {
        let mut panel = on_the_providers();
        let _ = panel.open_row(&EMPTY);
        let _ = panel.show_tab(SettingsTab::General, &EffectiveSettings::default(), &EMPTY);
        assert_eq!(panel.keys(), PanelKeys::Rows);
        let _ = panel.show_tab(
            SettingsTab::Providers,
            &EffectiveSettings::default(),
            &EMPTY,
        );
        assert_eq!(
            panel.keys(),
            PanelKeys::Rows,
            "coming back meets the list of providers"
        );

        let _ = panel.open_row(&EMPTY);
        let _ = panel.show_tab(
            SettingsTab::Providers,
            &EffectiveSettings::default(),
            &EMPTY,
        );
        assert_eq!(
            panel.keys(),
            PanelKeys::ProviderSettings,
            "asking again for the tab in view re-reads the providers and keeps the keys"
        );

        panel.close();
        panel.open();
        let _ = panel.show_tab(
            SettingsTab::Providers,
            &EffectiveSettings::default(),
            &EMPTY,
        );
        assert_eq!(panel.keys(), PanelKeys::Rows);
        assert_eq!(editing(&panel), "provider.codex.enabled");
    }

    /// Stepping in is the Providers' own: a Setting's row on any other tab has
    /// no Settings of its own to step into, and stepping out of nothing leaves
    /// the panel as it was.
    #[test]
    fn only_a_provider_is_stepped_into() {
        let mut panel = SettingsPanel::default();
        panel.open();
        // General opens on the row heading it with the software update, which
        // stands for no Setting.
        let before = panel.selected_key(&EMPTY);
        panel.leave_provider();
        assert_eq!(panel.selected_key(&EMPTY), before);
        for _ in SCHEMA
            .iter()
            .filter(|descriptor| descriptor.group == SettingGroup::General)
        {
            let _ = panel.open_row(&EMPTY);
            assert_eq!(panel.keys(), PanelKeys::Rows);
            panel.select_next(&EMPTY);
        }
    }

    /// A pointer reaches every list the frame drew and nothing beside it: a
    /// row of the Providers takes the keys back to them, and one of the
    /// focused Provider's own Settings takes them in onto it.
    #[test]
    fn a_pointer_focuses_a_provider_or_one_of_its_settings_and_never_edits() {
        let mut panel = on_the_providers();
        let settings = EffectiveSettings::default();
        panel.record_layout(
            PanelLayout::new(0..100, None)
                .with_rows(Some(RowWindow {
                    top: 2,
                    first: 0,
                    count: 3,
                    columns: 0..50,
                }))
                .with_provider_settings(Some(RowWindow {
                    top: 6,
                    first: 0,
                    count: 3,
                    columns: 51..100,
                })),
        );

        assert_eq!(
            panel.focus_at(60, 7, &settings, &EMPTY),
            AvailabilityRead::None
        );
        assert_eq!(panel.keys(), PanelKeys::ProviderSettings);
        assert_eq!(editing(&panel), "provider.codex.approvalPolicy");

        for (column, row) in [(60, 9), (60, 5), (50, 7), (100, 7)] {
            let _ = panel.focus_at(column, row, &settings, &EMPTY);
            assert_eq!(
                editing(&panel),
                "provider.codex.approvalPolicy",
                "a pointer at ({column}, {row}) lands on nothing"
            );
        }

        let _ = panel.focus_at(10, 3, &settings, &EMPTY);
        assert_eq!(panel.keys(), PanelKeys::Rows);
        assert_eq!(editing(&panel), "provider.copilot.enabled");
        let _ = panel.open_row(&EMPTY);
        assert_eq!(
            editing(&panel),
            "provider.copilot.permissions",
            "pointing at another provider starts its settings afresh"
        );
        let _ = panel.focus_at(10, 3, &settings, &EMPTY);
        assert_eq!(
            panel.keys(),
            PanelKeys::Rows,
            "pointing at the provider already focused takes the keys back to the list"
        );
    }

    /// The Providers tab is the one tab a Setting's key decides: it is built
    /// from the Providers themselves, so a Provider Setting grouped elsewhere
    /// would vanish from under the Provider it configures, and a Setting
    /// configuring no Provider grouped there would surface under one it has
    /// nothing to do with. An Experimental Setting is the exception, kept on the
    /// tab that tells a reader it is still finding its shape, and left out of
    /// the Provider's own for the same reason. Which of the remaining tabs a
    /// Setting lands on is the schema's own call, which is what makes moving one
    /// a one-line change.
    #[test]
    fn a_settled_setting_is_grouped_with_the_providers_exactly_when_it_configures_one() {
        for descriptor in SCHEMA {
            if descriptor.group == SettingGroup::Experimental {
                continue;
            }
            let configures_a_provider = descriptor.key.starts_with("provider.");
            assert_eq!(
                descriptor.group == SettingGroup::Providers,
                configures_a_provider,
                "{} is grouped as {:?} while it configures {}",
                descriptor.key,
                descriptor.group,
                if configures_a_provider {
                    "a provider"
                } else {
                    "no provider"
                }
            );
        }
    }

    #[test]
    fn an_experimental_setting_configuring_a_provider_is_not_among_the_providers_own() {
        let copilot = crate::protocol::ProviderId::new("copilot");
        assert_eq!(
            provider_settings(&copilot)
                .iter()
                .map(|descriptor| descriptor.key)
                .collect::<Vec<_>>(),
            ["provider.copilot.permissions"]
        );
    }

    fn inventory_entry(
        id: &str,
        kind: ProviderKind,
        source: ProviderSource,
        enabled: bool,
    ) -> ProviderInventoryEntry {
        ProviderInventoryEntry {
            id: ProviderId::new(id),
            display_name: id.to_owned(),
            kind,
            source,
            shadowed: Vec::new(),
            enabled,
            availability: ProviderCatalogStatus::Fresh,
            launch: None,
            registry: None,
            manual: None,
        }
    }

    /// An inventory holding the Native Providers, `zed` defined by hand and
    /// `goose` found on this machine, turned on where `goose_on`.
    fn acp_inventory(goose_on: bool) -> InventoryHold {
        let mut providers = NATIVE_PROVIDER_IDS
            .iter()
            .map(|id| {
                let mut entry =
                    inventory_entry(id, ProviderKind::Native, ProviderSource::Native, true);
                entry.display_name =
                    shaman_client_model::providers::name_without_catalog(&entry.id).to_owned();
                entry
            })
            .collect::<Vec<_>>();
        let mut manual = inventory_entry("zed", ProviderKind::Acp, ProviderSource::Manual, true);
        manual.manual = Some(ManualAcpProvider {
            display_name: None,
            acp: crate::protocol::AcpLaunch {
                command: "zed".to_owned(),
                args: Vec::new(),
                env: crate::protocol::AcpEnv::default(),
            },
        });
        providers.push(manual);
        providers.push(inventory_entry(
            "goose",
            ProviderKind::Acp,
            ProviderSource::AutoDetected,
            goose_on,
        ));
        let mut hold = InventoryHold::default();
        let request = hold.ask().expect("the first read goes out");
        let _ = hold.adopt(request, ProviderInventory { providers });
        hold
    }

    fn editing_in(panel: &SettingsPanel, inventory: &InventoryHold) -> String {
        panel
            .selected_key(inventory)
            .expect("an open panel always has a setting an edit would act on")
    }

    /// An ACP Provider set up joins the Providers by ID, one only found waits
    /// beneath a heading of its own, and focus passes over each heading.
    #[test]
    fn a_detected_provider_waits_beneath_its_own_heading_which_focus_passes_over() {
        let mut panel = on_the_providers();
        let inventory = acp_inventory(false);
        let rows = panel.rows(&EffectiveSettings::default(), &[], &inventory);
        let labels = rows
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            labels[..7],
            [
                "Configured providers",
                "Codex",
                "Copilot",
                "Claude",
                "zed",
                "Detected on this machine",
                "goose"
            ]
        );
        assert_eq!(editing_in(&panel, &inventory), "provider.codex.enabled");
        for _ in 0..4 {
            panel.select_next(&inventory);
        }
        assert_eq!(
            editing_in(&panel, &inventory),
            "provider.goose.enabled",
            "walking down passes over the heading"
        );
        assert_eq!(
            panel.cycle(&EffectiveSettings::default(), false, &inventory),
            Some(SettingMutation::ProviderAcp {
                provider: ProviderId::new("goose"),
                pin: AcpProviderPin::Enabled(Some(true)),
            }),
            "Space turns a provider found here on"
        );

        // Turned on, it joins the configured providers, and focus goes with it.
        let promoted = acp_inventory(true);
        assert_eq!(
            editing_in(&panel, &promoted),
            "provider.goose.enabled",
            "focus follows the provider, not the row it stood on"
        );
    }

    /// Stepping in to a Provider only found offers turning it on first.
    #[test]
    fn enter_on_a_detected_provider_offers_enabling_it() {
        let mut panel = on_the_providers();
        let inventory = acp_inventory(false);
        for _ in 0..4 {
            panel.select_next(&inventory);
        }
        assert!(panel.open_row(&inventory).is_none(), "Enter steps in");
        assert!(panel.focused_own_items(&inventory)[0] == OwnItem::Enable);
        let Some(RowOpened::Enable(mutation)) = panel.open_row(&inventory) else {
            panic!("Enter on Enable turns it on");
        };
        assert_eq!(
            mutation,
            SettingMutation::ProviderAcp {
                provider: ProviderId::new("goose"),
                pin: AcpProviderPin::Enabled(Some(true)),
            }
        );
    }

    /// Removing a definition by hand is asked twice, and any move takes the
    /// first asking back.
    #[test]
    fn removing_a_definition_is_asked_twice() {
        let mut panel = on_the_providers();
        let inventory = acp_inventory(false);
        for _ in 0..3 {
            panel.select_next(&inventory);
        }
        assert_eq!(editing_in(&panel, &inventory), "provider.zed.enabled");
        let _ = panel.open_row(&inventory);
        let remove = panel
            .focused_own_items(&inventory)
            .iter()
            .position(|item| *item == OwnItem::Act(ServerAct::Removal(RemovalKind::Remove)))
            .expect("a definition by hand can be removed");
        for _ in 0..remove {
            panel.select_next(&inventory);
        }
        assert!(
            panel.open_row(&inventory).is_none(),
            "asking once asks to confirm"
        );
        panel.select_next(&inventory);
        panel.select_previous(&inventory);
        assert!(
            panel.open_row(&inventory).is_none(),
            "a move took the first asking back"
        );
        let Some(RowOpened::Act { provider, ask, .. }) = panel.open_row(&inventory) else {
            panic!("asking again removes it");
        };
        assert_eq!((provider.as_str(), ask), ("zed", ProviderAsk::Remove));
    }
}
