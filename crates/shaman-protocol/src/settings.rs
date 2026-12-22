//! What every Client reads of the Settings schema: each Setting's key, its
//! label and description, the group whose tab presents it, its scope and so
//! which Client it governs, what a Sidekick may do with it, the values it
//! takes, each in plain words where its spelling is a Provider's own, the
//! change each of them sends, and its built-in default. A Client lists and
//! changes Settings from this alone, so the desktop app's settings view and
//! the TUI's panel read one table, and a Setting reaches both by being
//! declared here.
//!
//! What only the Server needs of a Setting is declared beside it in the root
//! package, by the mutation that resets it: how a Config Document's value of it
//! is read, and what becomes of an outside edit of the document. Nothing here
//! is sent over a wire: both sides are built with the same table.

use std::{
    borrow::Cow,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    num::IntErrorKind,
    path::Path,
};

use crate::{
    AcpProviderPin, AcpProviderSettings, AfterWorktreeCreation, AgentSelection, AppearanceMode,
    AsideVisibility, AutoReclaim, AutoSettle, BrokerForgeWrites, ClaudePermissionMode,
    CodexApprovalPolicy, CodexSandboxMode, CommandAutoExpand, CopilotPermissions, DerivationErrand,
    EffectiveSettings, FoldPosture, GroupPosture, LandingPage, MAX_DIRECT_HOSTNAMES,
    MAX_WRITING_STYLE_INSTRUCTIONS_CHARS, NotificationEvents, PenaltyThreshold, PreviewBrowserMode,
    ProviderId, ReasoningSummaryDetail, ReasoningVisibility, RelayAddressError,
    ScheduledCompactionSessions, ServingUdpPort, SessionContentWidth, SettingMutation,
    SettingScope, SidebarRowDensity, SidebarScope, SidebarVisibility, SubagentInactivityTimeout,
    TextSelectionCopy, TextSelectionPlainText, ToolCallVisibility, UpdateMode, VisualDisplayMode,
    WritingStyle, holdable_relay_address, holdable_relay_addresses, holdable_serving_hostname,
    holdable_serving_hostnames, parse_relay_address, parse_serving_hostname,
};

use keys::*;

/// The dotted key of each Setting, named once so the schema, the typed
/// mutations that edit it and the Config Documents that pin it can never drift
/// apart.
pub mod keys {
    pub const APPEARANCE_THEME: &str = "appearance.theme";
    pub const APPEARANCE_MODE: &str = "appearance.mode";
    pub const APPEARANCE_LANDING_PAGE: &str = "appearance.landingPage";
    pub const APPEARANCE_SHOW_ICONS: &str = "appearance.showIcons";
    pub const TEXT_SELECTION_COPY: &str = "textSelection.copy";
    pub const TEXT_SELECTION_PLAIN_TEXT: &str = "textSelection.plainText";
    pub const COMPOSER_COLLAPSE_PASTES: &str = "composer.collapsePastes";
    pub const TRANSCRIPT_DEFAULT_FOLD_POSTURE: &str = "transcript.defaultFoldPosture";
    pub const TRANSCRIPT_GROUPS: &str = "transcript.groups";
    pub const TRANSCRIPT_REASONING_VISIBILITY: &str = "transcript.reasoningVisibility";
    pub const TRANSCRIPT_TOOL_CALL_VISIBILITY: &str = "transcript.toolCallVisibility";
    pub const TRANSCRIPT_COMMAND_AUTO_EXPAND: &str = "transcript.commandAutoExpand";
    pub const TRANSCRIPT_IMAGE_PREVIEWS: &str = "transcript.imagePreviews";
    pub const TRANSCRIPT_COMPACT_PROGRESS: &str = "transcript.compactProgress";
    pub const SESSION_CONTENT_WIDTH: &str = "session.contentWidth";
    // Scoped to Titles and Icons alone rather than Errand-wide, so a compaction
    // Errand arriving later gets its own key and turning these off can never
    // silently disable work that has nothing to do with them.
    pub const DERIVATION_ERRAND: &str = "derivation.errand";
    pub const SIDEBAR_INITIAL_VISIBILITY: &str = "sidebar.initialVisibility";
    pub const SIDEBAR_INITIAL_WIDTH: &str = "sidebar.initialWidth";
    pub const SIDEBAR_INITIAL_SCOPE: &str = "sidebar.initialScope";
    pub const SIDEBAR_AUTO_SETTLE: &str = "sidebar.autoSettle";
    pub const SIDEBAR_ROW_DENSITY: &str = "sidebar.rowDensity";
    pub const ASIDE_INITIAL_VISIBILITY: &str = "aside.initialVisibility";
    pub const ASIDE_INITIAL_WIDTH: &str = "aside.initialWidth";
    pub const NOTIFICATIONS_EVENTS: &str = "notifications.events";
    pub const WORKTREE_AUTO_RECLAIM: &str = "worktree.autoReclaim";
    pub const WORKTREE_AFTER_CREATION: &str = "worktree.afterCreation";
    pub const WORKTREE_NEW_FOR_ISSUES: &str = "worktree.newForIssues";
    pub const WORKSPACE_ROOTS: &str = "workspace.roots";
    pub const SOURCE_CONTROL_WRITING_STYLE: &str = "sourceControl.writingStyle";
    pub const SOURCE_CONTROL_WRITING_STYLE_INSTRUCTIONS: &str =
        "sourceControl.writingStyleInstructions";
    pub const PROVIDER_CODEX_ENABLED: &str = "provider.codex.enabled";
    pub const PROVIDER_CODEX_REASONING_SUMMARY: &str = "provider.codex.reasoningSummary";
    pub const PROVIDER_CODEX_APPROVAL_POLICY: &str = "provider.codex.approvalPolicy";
    pub const PROVIDER_CODEX_SANDBOX_MODE: &str = "provider.codex.sandboxMode";
    pub const PROVIDER_COPILOT_ENABLED: &str = "provider.copilot.enabled";
    pub const PROVIDER_COPILOT_PERMISSIONS: &str = "provider.copilot.permissions";
    pub const PROVIDER_COPILOT_FUSION_TIERS: &str = "provider.copilot.fusionTiers";
    pub const PROVIDER_CLAUDE_ENABLED: &str = "provider.claude.enabled";
    pub const PROVIDER_CLAUDE_PERMISSION_MODE: &str = "provider.claude.permissionMode";
    pub const SERVING_ENABLED: &str = "serving.enabled";
    pub const SERVING_LISTENER: &str = "serving.listener";
    pub const SERVING_PORT: &str = "serving.port";
    pub const SERVING_UDP_PORT: &str = "serving.udpPort";
    pub const SERVING_BIND_ADDRESS: &str = "serving.bindAddress";
    pub const SERVING_RELAYS: &str = "serving.relays";
    pub const SERVING_HOSTNAMES: &str = "serving.hostnames";
    pub const SERVING_DISCOVERY: &str = "serving.discovery";
    pub const NETWORK_MAP_TAILSCALE: &str = "networkMap.tailscale";
    pub const SERVER_DESCRIPTION: &str = "server.description";
    pub const BROKER_ENABLED: &str = "broker.enabled";
    pub const BROKER_CROSS_WORKSPACE_SUBAGENTS: &str = "broker.crossWorkspaceSubagents";
    pub const BROKER_FORGE_WRITES: &str = "broker.forgeWrites";
    pub const BROKER_MAX_DEPTH: &str = "broker.maxDepth";
    pub const BROKER_SUBAGENT_INACTIVITY_TIMEOUT: &str = "broker.subagentInactivityTimeout";
    pub const BROKER_MAX_CONCURRENT_SUBAGENTS: &str = "broker.maxConcurrentSubagents";
    pub const COMPACTION_SCHEDULED_ENABLED: &str = "compaction.scheduled.enabled";
    pub const COMPACTION_SCHEDULED_MINIMUM_PENALTY: &str = "compaction.scheduled.minimumPenalty";
    pub const COMPACTION_SCHEDULED_SESSIONS: &str = "compaction.scheduled.sessions";
    pub const UPDATES_MODE: &str = "updates.mode";
    pub const INTERACTIVE_PAIRING: &str = "interactive_pairing";
    pub const VISUALS_PREVIEW_BROWSER: &str = "visuals.previewBrowser";
    pub const VISUALS_DISPLAY: &str = "visuals.display";
    pub const FORGE_HOSTS: &str = "forge.hosts";
    /// The group every Provider's Settings are keyed under, an ACP
    /// Provider's as `provider.<id>.<name>`.
    pub const PROVIDER: &str = "provider";
    pub const ACP_PROVIDER_ENABLED: &str = "enabled";
    pub const ACP_PROVIDER_DISPLAY_NAME: &str = "displayName";
    pub const ACP_PROVIDER_PERMISSIONS: &str = "permissions";
    pub const ACP_PROVIDER_LAUNCH: &str = "acp";
}

/// Which company a Setting keeps in the settings panel, which is the whole of
/// what a Setting says about its own presentation: the panel maps a group to
/// the tab that lists it, so moving a Setting between tabs stays a one-line
/// schema change and a Setting can never belong to two.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingGroup {
    /// Settings governing how every Client surface is painted.
    Appearance,
    /// Settings that configure no Provider.
    General,
    /// Settings governing how a Transcript is drawn.
    Transcript,
    /// Settings scoped to one Provider, which the panel presents beside the
    /// Provider they configure rather than in a flat list.
    Providers,
    /// Settings governing source-control behavior owned by the Server.
    SourceControl,
    /// Settings governing the services beyond Shaman a Server reaches on its
    /// user's behalf: the Forge Hosts it speaks to (ADR-0109).
    Integrations,
    /// Broker settings.
    Orchestration,
    /// This machine’s remote access and network settings.
    RemoteAccess,
    /// Settings still finding their shape, kept apart so a reader meets them
    /// knowing as much. Nothing else follows from the group: an experimental
    /// Setting is loaded, pinned, and edited exactly like any other, and
    /// settling one is a one-line move to the group it belongs in.
    Experimental,
}

impl SettingGroup {
    /// Every group, in the order the schema declares them.
    pub const ALL: [Self; 9] = [
        Self::Appearance,
        Self::General,
        Self::Transcript,
        Self::Providers,
        Self::Integrations,
        Self::SourceControl,
        Self::Orchestration,
        Self::RemoteAccess,
        Self::Experimental,
    ];

    /// The group's name where Settings are named in words rather than drawn
    /// as the panel's tabs, which is what a Sidekick narrows a listing of
    /// Settings by.
    pub fn name(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::General => "general",
            Self::Transcript => "transcript",
            Self::Providers => "providers",
            Self::Integrations => "integrations",
            Self::SourceControl => "source_control",
            Self::Orchestration => "orchestration",
            Self::RemoteAccess => "remote_access",
            Self::Experimental => "experimental",
        }
    }

    /// Sentence-cased group label presented to the user in the settings panel's
    /// tabs, category rail, and group headings.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::General => "General",
            Self::Transcript => "Transcript",
            Self::Providers => "Providers",
            Self::Integrations => "Integrations",
            Self::SourceControl => "Source control",
            Self::Orchestration => "Orchestration",
            Self::RemoteAccess => "Remote access",
            Self::Experimental => "Experimental",
        }
    }

    /// The group `name` names, if any.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }
}

/// How the Forge Hosts a Server's Settings name read: each host, and what
/// its Settings say of it where that is not the default.
fn spell_forge_hosts(settings: &EffectiveSettings) -> String {
    if settings.forge.hosts.is_empty() {
        return "none".to_owned();
    }
    settings
        .forge
        .hosts
        .iter()
        .map(|(host, config)| {
            let mut said = Vec::new();
            if !config.enabled {
                said.push("off".to_owned());
            }
            if let Some(user) = &config.preferred_user {
                said.push(format!("as {user}"));
            }
            if !config.ssh_aliases.is_empty() {
                said.push(format!("aliases {}", config.ssh_aliases.join(" ")));
            }
            if said.is_empty() {
                host.clone()
            } else {
                format!("{host} ({})", said.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// What a Sidekick may do with a Setting through its Tools (ADR 0043),
/// declared on every Setting so none reaches a Sidekick without its author
/// having chosen how, and so Clients can present the same rule in their
/// settings details. A Sidekick reads and changes Settings as the settings
/// panel does, save those through which one Agent could widen what another is
/// allowed, do what no later change undoes, or open the machine to another.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SidekickAccess {
    /// A Sidekick reads the Setting and changes it.
    ReadAndChange,
    /// A Sidekick reads the Setting but never changes it: one bounding what an
    /// Agent may do, one whose effect no later change can undo, or one that
    /// decides something only the user chooses. `why` says which, in words that
    /// follow "since".
    ReadOnly { why: &'static str },
    /// A Sidekick is told nothing of the Setting, not even its value: one
    /// governing Serving or a Pairing.
    Hidden,
}

impl SidekickAccess {
    /// Plain-English phrasing of what a Sidekick may do with a Setting, shared
    /// by the TUI's details pane and the desktop app's per-row metadata
    /// disclosure.
    pub fn words(self) -> Cow<'static, str> {
        match self {
            Self::ReadAndChange => Cow::Borrowed("read and change"),
            Self::ReadOnly { why } => Cow::Owned(format!("read only, since {why}")),
            Self::Hidden => Cow::Borrowed("hidden from them"),
        }
    }
}

/// What each Setting an Approval Posture is made of declares: a Provider's own
/// values for which Tool uses ask (ADR 0026), which every Session on that
/// Provider follows until the user overrides its posture.
pub const APPROVAL_POSTURE_ACCESS: SidekickAccess = SidekickAccess::ReadOnly {
    why: "it is part of an approval posture, which bounds what agents may do without asking \
          the user",
};

/// What each Setting governing how copy is written for the user declares: it
/// words the Prompt of an Errand Shaman runs on the user's behalf.
pub const WRITING_STYLE_ACCESS: SidekickAccess = SidekickAccess::ReadOnly {
    why: "it shapes what is asked of a provider on the user's behalf",
};

/// What each Setting governing scheduled Compaction declares: with it, Shaman
/// spends on the user's behalf without being asked in the moment (ADR 0073).
pub const SCHEDULED_COMPACTION_ACCESS: SidekickAccess = SidekickAccess::ReadOnly {
    why: "it lets Shaman spend on the user's behalf without asking, which is the user's to allow",
};

/// What a Client reads of one Setting: what a Config Document calls it, how a
/// person reads it, where it is presented and what it governs, what a Sidekick
/// may do with it, what it may hold, and the change each of those values sends.
/// The Server declares what else it needs of the Setting beside it, by its
/// [`reset`](Self::reset).
///
/// A surface picks a control by the kind of value alone: a Fixed Setting whose
/// choices are spelled `true` and `false` is a toggle, and nothing else marks
/// one so.
pub struct SettingDescriptor {
    /// Dotted camelCase path of the Setting in a Config Document.
    pub key: &'static str,
    /// What the Setting is called where a person reads it rather than writes it.
    pub label: &'static str,
    /// What choosing between its values means, in one line.
    pub description: &'static str,
    /// Which tab of the settings panel presents this Setting.
    pub group: SettingGroup,
    /// Whether it governs a Client or the Server, and for a Client Setting
    /// which kind of Client: a Client lists and offers only the Settings
    /// [`SettingScope::offered_to`] it.
    pub scope: SettingScope,
    /// What a Sidekick may do with this Setting through its Tools.
    pub sidekick: SidekickAccess,
    /// What the Setting accepts, and whether the schema can name all of it.
    pub values: SettingValues,
    /// The mutation that takes this Setting's pin out of the Config Document,
    /// so the built-in default resumes. Each Setting has a variant of
    /// [`SettingMutation`] of its own, so this also names the Setting. A
    /// Setting made for a test alone borrows a real one's variant, since the
    /// value in force is read from the typed field that variant names.
    pub reset: SettingMutation,
}

/// What a Setting accepts. Almost every Setting is Fixed: a set of compile-time
/// choices, which is what lets a client cycle one through its values and what
/// lets a diagnostic tell a reader exactly what to type. A Setting whose values
/// are not all known until Shaman is running — one holding an Agent Selection
/// discovered from a Provider, say — cannot be written down that way, so an
/// Open one names the values the schema can and describes the rest.
pub enum SettingValues {
    /// The whole of what the Setting accepts, in the order a reader cycles
    /// them.
    Fixed(&'static [SettingChoice]),
    /// A Setting the schema can only partly enumerate.
    Open {
        /// The values the schema does name, in the order a reader cycles them.
        named: &'static [SettingChoice],
        /// What the values it does not name are, phrased to stand as the last
        /// item of a diagnostic's list of accepted values — "an Agent
        /// Selection". A reader cannot be told what to type here, so they are
        /// told what kind of thing belongs instead.
        accepts: &'static str,
        /// How the value in force reads when it is none of the named ones, so
        /// a surface presenting the Setting draws what it holds rather than a
        /// confession that it cannot say. Total, because the Setting can spell
        /// anything its own typed field is able to hold.
        spell: fn(&EffectiveSettings) -> String,
        /// Where a reader chooses one of those unnamed values, for a Setting
        /// whose unnamed values are theirs to pick. `None` where they are not:
        /// a Setting holding something Shaman worked out for itself offers the
        /// reader the named values and nothing more.
        chosen_at: Option<SettingChoiceSurface>,
    },
}

/// The surface a reader chooses an Open Setting's unnamed value at, and the pin
/// that puts what they chose in force. The surface is one Shaman already has, so
/// a Setting holding a value too rich to cycle through costs no second place to
/// choose that kind of value.
#[derive(Clone, Copy)]
pub enum SettingChoiceSurface {
    /// The Model picker, which is where every Agent Selection in Shaman is
    /// chosen.
    AgentSelection {
        /// The Selection in force, where the Setting is holding one, so the
        /// picker opens on the Model the reader already chose rather than at
        /// the top of the list.
        current: fn(&EffectiveSettings) -> Option<AgentSelection>,
        /// What the Selection they choose becomes.
        pin: fn(AgentSelection) -> SettingMutation,
    },
    /// A numeric editor whose complete behavior is declared by the Setting.
    /// The panel only hosts the editor; it never needs to know which typed
    /// field the number belongs to or how that Setting spells it.
    Numeric(NumericSettingChoice),
    /// A Theme picker carrying only the current name and the mutation that
    /// pins a chosen name. The picker need not know which Setting opened it.
    Theme {
        current: fn(&EffectiveSettings) -> String,
        pin: fn(String) -> SettingMutation,
    },
    /// A list editor whose rows the reader adds, edits and removes, saved as
    /// one pin of the whole list. Like the numeric editor it is declared whole
    /// by the Setting, so the panel hosts it for any Setting holding a list of
    /// strings.
    TextList(TextListSettingChoice),
    /// An editor for one or more lines of text, held to a length and saved as one
    /// pin. Like the numeric and list editors it is declared whole by the
    /// Setting, so a surface hosts it for any Setting holding text.
    Text(TextSettingChoice),
}

/// Everything a reusable text editor needs to edit one Setting holding lines
/// of text. The Server's loader holds a Config Document's text to the same
/// rule, read off [`Self::refusal`].
#[derive(Clone, Copy, Debug)]
pub struct TextSettingChoice {
    label: &'static str,
    placeholder: &'static str,
    max_chars: usize,
    single_line: bool,
    seed: fn(&EffectiveSettings) -> String,
    pin: fn(String) -> SettingMutation,
    /// What is said quietly beside the text where `settings` leave it without
    /// effect.
    inactive: fn(&EffectiveSettings) -> Option<&'static str>,
}

impl TextSettingChoice {
    pub const fn new(
        label: &'static str,
        placeholder: &'static str,
        max_chars: usize,
        seed: fn(&EffectiveSettings) -> String,
        pin: fn(String) -> SettingMutation,
    ) -> Self {
        Self {
            label,
            placeholder,
            max_chars,
            single_line: false,
            seed,
            pin,
            inactive: |_| None,
        }
    }

    /// The same text, said by `inactive` to have no effect where other
    /// Settings leave it none. It is shown and kept all the same.
    pub const fn inactive_where(
        self,
        inactive: fn(&EffectiveSettings) -> Option<&'static str>,
    ) -> Self {
        Self { inactive, ..self }
    }

    /// What the text is, for the editor's heading.
    pub fn label(self) -> &'static str {
        self.label
    }

    /// What the empty editor reads.
    pub fn placeholder(self) -> &'static str {
        self.placeholder
    }

    /// The most characters the text may run to.
    pub fn max_chars(self) -> usize {
        self.max_chars
    }

    /// The text in force, which the editor opens on.
    pub fn seed(self, settings: &EffectiveSettings) -> String {
        (self.seed)(settings)
    }

    /// Why the text has no effect as `settings` stand, where it has none.
    pub fn inactive(self, settings: &EffectiveSettings) -> Option<&'static str> {
        (self.inactive)(settings)
    }

    /// Whether Enter saves instead of inserting a line break.
    pub fn single_line(self) -> bool {
        self.single_line
    }

    /// Normalize a complete value only after editing, so typing a space keeps it.
    pub fn normalized(self, text: &str) -> String {
        let clean = self.clean_input(text);
        if self.single_line {
            crate::one_line_description(&clean)
        } else {
            clean
        }
    }

    /// Normalize pasted line endings and strip control characters.
    pub fn clean_input(self, text: &str) -> String {
        let clean: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|character| matches!(character, '\n' | '\t') || !character.is_control())
            .collect();
        if self.single_line {
            clean.replace(['\n', '\t'], " ")
        } else {
            clean
        }
    }

    /// How many characters of the most it may hold `text` runs to, as the
    /// editor counts them: `12 / 2,000`.
    pub fn counter(self, text: &str) -> String {
        format!(
            "{} / {}",
            grouped(self.normalized(text).chars().count()),
            grouped(self.max_chars)
        )
    }

    /// The most the text may run to, in words: `2,000 characters`.
    pub fn most(self) -> String {
        format!("{} characters", grouped(self.max_chars))
    }

    /// Why the Setting refuses `text`, where it does.
    pub fn refusal(self, text: &str) -> Option<String> {
        (self.normalized(text).chars().count() > self.max_chars)
            .then(|| format!("it may run to {} at most", self.most()))
    }

    /// The one mutation pinning `text`, or why the Setting refuses it.
    pub fn accept(self, text: &str) -> Result<SettingMutation, String> {
        match self.refusal(text) {
            Some(refusal) => Err(refusal),
            None => Ok((self.pin)(self.normalized(text))),
        }
    }
}

/// `count` with its thousands set apart: `2,000`.
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub const MAX_SERVER_DESCRIPTION_CHARS: usize = 300;

const SERVER_DESCRIPTION_TEXT: TextSettingChoice = TextSettingChoice {
    single_line: true,
    ..TextSettingChoice::new(
        "Server description",
        "Describe this machine",
        MAX_SERVER_DESCRIPTION_CHARS,
        |settings| settings.server.description.clone(),
        |text| SettingMutation::ServerDescription { value: Some(text) },
    )
};

/// The user's own writing instructions' text.
pub const WRITING_STYLE_INSTRUCTIONS_TEXT: TextSettingChoice = TextSettingChoice::new(
    "Writing instructions",
    "How commit messages and pull requests should read",
    MAX_WRITING_STYLE_INSTRUCTIONS_CHARS,
    |settings| settings.source_control.writing_style_instructions.clone(),
    |text| SettingMutation::SourceControlWritingStyleInstructions { value: Some(text) },
)
.inactive_where(|settings| {
    (settings.source_control.writing_style != WritingStyle::CustomInstructions)
        .then_some("Applies when writing style is Custom instructions")
});

/// Everything a reusable numeric editor needs to edit one Setting. Callers
/// receive the seed text and either a complete typed mutation or the concise
/// validation explanation; the numeric value and its Setting-specific
/// conversion stay behind this interface.
#[derive(Clone, Copy, Debug)]
pub struct NumericSettingChoice {
    label: &'static str,
    seed: fn(&EffectiveSettings) -> u64,
    validate: fn(&str) -> Result<u64, &'static str>,
    spell: fn(u64) -> String,
    pin: fn(u64) -> SettingMutation,
}

impl NumericSettingChoice {
    pub const fn new(
        label: &'static str,
        seed: fn(&EffectiveSettings) -> u64,
        validate: fn(&str) -> Result<u64, &'static str>,
        spell: fn(u64) -> String,
        pin: fn(u64) -> SettingMutation,
    ) -> Self {
        Self {
            label,
            seed,
            validate,
            spell,
            pin,
        }
    }

    pub fn label(self) -> &'static str {
        self.label
    }

    pub fn seed(self, settings: &EffectiveSettings) -> String {
        (self.seed)(settings).to_string()
    }

    pub fn parse(&self, input: &str) -> Result<u64, &'static str> {
        (self.validate)(input)
    }

    pub fn accept(self, input: &str) -> Result<SettingMutation, &'static str> {
        self.parse(input).map(self.pin)
    }

    pub fn spell(self, value: u64) -> String {
        (self.spell)(value)
    }

    pub fn preview(&self, input: &str) -> Option<String> {
        let value = self.parse(input).ok()?;
        let spelled = self.spell(value);
        (spelled != value.to_string()).then_some(spelled)
    }
}

/// Everything a reusable list editor needs to edit one Setting holding a list
/// of strings. The editor keeps rows of text and hands back the whole list,
/// which becomes one typed mutation or names the first entry the Setting
/// refuses; which typed field the list belongs to, and what one entry must be,
/// stay behind this interface. The Server's loader holds a Config Document's
/// list to the same rule, read off [`Self::admits`], so the editor and the
/// document can never disagree about an entry.
#[derive(Clone, Copy, Debug)]
pub struct TextListSettingChoice {
    label: &'static str,
    placeholder: &'static str,
    /// What every entry must be, in words that follow "is not".
    entry: &'static str,
    admits: fn(&str) -> bool,
    /// Why an entry it does not admit cannot be used, where that is more
    /// particular than what every entry must be.
    explain: fn(&str) -> Option<String>,
    seed: fn(&EffectiveSettings) -> Vec<String>,
    pin: fn(Vec<String>) -> SettingMutation,
    /// Whether each entry names a directory on the Server, which the editor
    /// may then choose in the Directory Browser rather than have typed.
    names_directories: bool,
    /// Optional maximum number of entries accepted by this list Setting.
    max_entries: Option<usize>,
}

/// An entry a list Setting refuses: where it stands in the list, and why,
/// naming it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedEntry {
    pub index: usize,
    pub reason: String,
}

impl TextListSettingChoice {
    pub const fn new(
        label: &'static str,
        placeholder: &'static str,
        entry: &'static str,
        admits: fn(&str) -> bool,
        seed: fn(&EffectiveSettings) -> Vec<String>,
        pin: fn(Vec<String>) -> SettingMutation,
    ) -> Self {
        Self {
            label,
            placeholder,
            entry,
            admits,
            explain: |_| None,
            seed,
            pin,
            names_directories: false,
            max_entries: None,
        }
    }

    /// Caps the list to at most `max_entries` entries.
    pub const fn with_max_entries(self, max_entries: usize) -> Self {
        Self {
            max_entries: Some(max_entries),
            ..self
        }
    }

    /// Maximum number of entries this list Setting accepts, if bounded.
    pub const fn max_entries(self) -> Option<usize> {
        self.max_entries
    }

    /// The same list, each entry of which names a directory on the Server.
    pub const fn of_directories(self) -> Self {
        Self {
            names_directories: true,
            ..self
        }
    }

    /// The same list, saying by `explain` why an entry it does not admit cannot
    /// be used, where that is more particular than what every entry must be.
    pub const fn explaining(self, explain: fn(&str) -> Option<String>) -> Self {
        Self { explain, ..self }
    }

    /// Whether each entry names a directory on the Server, so the editor
    /// offers the Directory Browser to choose one.
    pub fn names_directories(self) -> bool {
        self.names_directories
    }

    /// What the list holds, for the editor's heading.
    pub fn label(self) -> &'static str {
        self.label
    }

    /// What the row a reader adds an entry at reads before they type.
    pub fn placeholder(self) -> &'static str {
        self.placeholder
    }

    /// The entries in force, which the editor opens on.
    pub fn seed(self, settings: &EffectiveSettings) -> Vec<String> {
        (self.seed)(settings)
    }

    /// The one mutation pinning `entries` whole, or the first of them the
    /// Setting refuses, so nothing is pinned until every entry is one it takes.
    pub fn accept(self, entries: Vec<String>) -> Result<SettingMutation, RefusedEntry> {
        if let Some(index) = entries.iter().position(|entry| !(self.admits)(entry)) {
            return Err(RefusedEntry {
                index,
                reason: format!(
                    "\"{}\" {}",
                    entries[index],
                    self.fault(Some(&entries[index]))
                ),
            });
        }
        if let Some(limit) = self.max_entries
            && entries.len() > limit
        {
            return Err(RefusedEntry {
                index: limit,
                reason: format!("at most {limit} entries are allowed"),
            });
        }
        Ok((self.pin)(entries))
    }

    /// Whether the Setting takes `entry` as one of the list's.
    pub fn admits(self, entry: &str) -> bool {
        (self.admits)(entry)
    }

    /// What is wrong with `entry`, which the Setting does not take — `None` for
    /// one that is not even text — in words that follow what names it.
    pub fn fault(self, entry: Option<&str>) -> String {
        entry.and_then(self.explain).map_or_else(
            || format!("is not {}", self.entry),
            |why| format!("cannot be used: {why}"),
        )
    }

    /// What every entry must be, in words that follow "is not".
    pub fn entry(self) -> &'static str {
        self.entry
    }
}

/// Whether `root` names one directory on this machine however Shaman's working
/// directory moves: absolute, as this platform judges a path — a drive-rooted
/// one on Windows — or beginning with `~`, for the user's home. Whether
/// anything is there is no part of it, so a Root on an unplugged drive keeps
/// its place.
fn admits_workspace_root(root: &str) -> bool {
    root.starts_with('~') || Path::new(root).is_absolute()
}

/// The Workspace Roots' list, which onboarding offers as well as the panel.
pub const WORKSPACE_ROOTS_LIST: TextListSettingChoice = TextListSettingChoice::new(
    "Directories your work lives in",
    "add a root",
    "an absolute path or a path beginning with ~",
    admits_workspace_root,
    |settings| settings.workspace.roots.clone(),
    |roots| SettingMutation::WorkspaceRoots { value: Some(roots) },
)
.of_directories();

/// The Relays' list.
pub const SERVING_RELAYS_LIST: TextListSettingChoice = TextListSettingChoice::new(
    "Relays this server holds an entry for",
    "add a relay's address",
    "an https:// address of at most 512 characters naming a relay's host, or an http:// one on \
     this machine's loopback, with no credentials, query or fragment",
    |address| holdable_relay_address(address).is_some(),
    |settings| settings.serving.relays.clone(),
    |addresses| SettingMutation::ServingRelays {
        value: Some(holdable_relay_addresses(addresses)),
    },
)
.explaining(|address| match parse_relay_address(address) {
    Err(refusal @ RelayAddressError::NotHttps) => Some(refusal.to_string()),
    Err(RelayAddressError::Malformed) | Ok(_) => None,
});

/// The configured direct hostnames list (`serving.hostnames`, ADR-0119, #506, #1176).
pub const SERVING_HOSTNAMES_LIST: TextListSettingChoice = TextListSettingChoice::new(
    "Hostnames offered to paired peers",
    "host or host:443 (udp 8443)",
    "a hostname, HOST:PORT or HOST:PORT (udp PORT)",
    |entry| holdable_serving_hostname(entry).is_some(),
    |settings| settings.serving.hostnames.clone(),
    |entries| SettingMutation::ServingHostnames {
        value: Some(holdable_serving_hostnames(entries)),
    },
)
.with_max_entries(MAX_DIRECT_HOSTNAMES)
.explaining(|entry| {
    parse_serving_hostname(entry)
        .err()
        .map(|err| err.to_string())
});

fn spell_session_content_width(maximum: u64) -> String {
    format!("max {maximum} columns")
}

fn validate_session_content_width(value: &str) -> Result<u64, &'static str> {
    value
        .parse::<u64>()
        .ok()
        .filter(|maximum| *maximum >= 50)
        .ok_or("minimum: 50")
}

const SESSION_CONTENT_WIDTH_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Maximum columns",
    |settings| match settings.session.content_width {
        SessionContentWidth::Fill => 80,
        SessionContentWidth::Maximum(maximum) => maximum,
    },
    validate_session_content_width,
    spell_session_content_width,
    |maximum| SettingMutation::SessionContentWidth {
        value: Some(SessionContentWidth::Maximum(maximum)),
    },
);

fn spell_command_auto_expand(milliseconds: u64) -> String {
    format!("{milliseconds}ms")
}

fn validate_command_auto_expand(value: &str) -> Result<u64, &'static str> {
    value.parse::<u64>().map_err(|_| "a whole number")
}

const COMMAND_AUTO_EXPAND_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Delay in milliseconds",
    |settings| match settings.transcript.command_auto_expand {
        CommandAutoExpand::Off => CommandAutoExpand::DEFAULT_MILLIS,
        CommandAutoExpand::AfterMillis(milliseconds) => milliseconds,
    },
    validate_command_auto_expand,
    spell_command_auto_expand,
    |milliseconds| SettingMutation::TranscriptCommandAutoExpand {
        value: Some(CommandAutoExpand::AfterMillis(milliseconds)),
    },
);

fn spell_auto_settle_idle_days(days: u64) -> String {
    if days == 1 {
        "1 day".to_owned()
    } else {
        format!("{days} days")
    }
}

fn validate_auto_settle_idle_days(value: &str) -> Result<u64, &'static str> {
    value
        .parse::<u64>()
        .ok()
        .filter(|days| *days >= AutoSettle::MINIMUM_IDLE_DAYS)
        .ok_or("minimum: 1")
}

const SIDEBAR_AUTO_SETTLE_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Days idle",
    |settings| match settings.sidebar.auto_settle {
        // The built-in threshold, so a reader turning settling back on begins
        // where it began rather than at nothing.
        AutoSettle::Off => 3,
        AutoSettle::Idle(days) => days,
    },
    validate_auto_settle_idle_days,
    spell_auto_settle_idle_days,
    |days| SettingMutation::SidebarAutoSettle {
        value: Some(AutoSettle::Idle(days)),
    },
);

const WORKTREE_AUTO_RECLAIM_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Days before reclaim",
    |settings| match settings.worktree.auto_reclaim {
        AutoReclaim::Off => 14,
        AutoReclaim::AfterDays(days) => days,
    },
    |value| {
        value
            .parse::<u64>()
            .ok()
            .filter(|days| *days >= AutoReclaim::MINIMUM_DAYS)
            .ok_or("minimum: 1")
    },
    spell_auto_settle_idle_days,
    |days| SettingMutation::WorktreeAutoReclaim {
        value: Some(AutoReclaim::AfterDays(days)),
    },
);

/// The narrowest a side column — the Sidebar or the Aside — may be asked to
/// begin. It is the TUI's own floor for either column, so a launch width below
/// it could never be drawn.
pub const MINIMUM_SIDE_COLUMN_WIDTH: u64 = 24;

fn validate_side_column_width(value: &str) -> Result<u64, &'static str> {
    value
        .parse::<u64>()
        .ok()
        .filter(|columns| *columns >= MINIMUM_SIDE_COLUMN_WIDTH)
        .ok_or("minimum: 24")
}

const SIDEBAR_INITIAL_WIDTH_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Columns at launch",
    |settings| settings.sidebar.initial_width,
    validate_side_column_width,
    |columns| format!("{columns} columns"),
    |columns| SettingMutation::SidebarInitialWidth {
        value: Some(columns),
    },
);

const ASIDE_INITIAL_WIDTH_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Columns at launch",
    |settings| settings.aside.initial_width,
    validate_side_column_width,
    |columns| format!("{columns} columns"),
    |columns| SettingMutation::AsideInitialWidth {
        value: Some(columns),
    },
);

fn validate_serving_port(value: &str) -> Result<u64, &'static str> {
    value
        .parse::<u16>()
        .map(u64::from)
        .map_err(|_| "a port from 0 to 65535")
}

const SERVING_PORT_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Serving port",
    |settings| u64::from(settings.serving.port),
    validate_serving_port,
    |port| port.to_string(),
    |port| SettingMutation::ServingPort {
        value: Some(port as u16),
    },
);

fn validate_serving_udp_port(value: &str) -> Result<u64, &'static str> {
    value
        .parse::<std::num::NonZeroU16>()
        .map(|port| u64::from(port.get()))
        .map_err(|_| "a port from 1 to 65535")
}

const SERVING_UDP_PORT_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Serving UDP port",
    |settings| {
        u64::from(
            settings
                .serving
                .udp_port
                .fixed()
                .map_or_else(|| settings.serving.port.max(1), std::num::NonZeroU16::get),
        )
    },
    validate_serving_udp_port,
    |port| port.to_string(),
    |port| SettingMutation::ServingUdpPort {
        value: Some(ServingUdpPort::Fixed(
            std::num::NonZeroU16::new(port as u16).expect("validated nonzero UDP port"),
        )),
    },
);

/// The least a Broker cap counts: a tree of the top-level Session alone, or one
/// brokered Subagent at a time. A cap is typed rather than chosen from a list,
/// and like the side columns' widths it is bounded below alone: Shaman sets it no
/// maximum of its own. Its one ceiling is the most the `u32` the Broker counts
/// in can hold, which the Setting names — as the Serving port names the most a
/// port can be — so a count pinned past it is told so, rather than told of a
/// minimum it met.
pub const MINIMUM_BROKER_CAP: u32 = 1;

/// What either Broker cap accepts, both ends of its bound named.
const BROKER_CAP_ACCEPTS: &str = "an integer from 1 to 4294967295";

fn validate_broker_cap(value: &str) -> Result<u64, &'static str> {
    match value.parse::<u32>() {
        Ok(cap) if cap >= MINIMUM_BROKER_CAP => Ok(u64::from(cap)),
        Err(error) if *error.kind() == IntErrorKind::PosOverflow => Err("maximum: 4294967295"),
        // A cap of none, and no cap typed at all, both fall short of the least.
        _ => Err("minimum: 1"),
    }
}

/// The count an accepted edit pins: the numeric editor only hands its pin what
/// [`validate_broker_cap`] took, which parsed as the `u32` a cap is kept in.
fn accepted_broker_cap(cap: u64) -> u32 {
    u32::try_from(cap).expect("an accepted broker cap fits the u32 it is kept in")
}

const BROKER_MAX_DEPTH_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Sessions deep",
    |settings| u64::from(settings.broker.max_depth),
    validate_broker_cap,
    |depth| depth.to_string(),
    |depth| SettingMutation::BrokerMaxDepth {
        value: Some(accepted_broker_cap(depth)),
    },
);

const INACTIVITY_SECONDS: NumericSettingChoice = NumericSettingChoice::new(
    "Seconds without output",
    |settings| {
        settings
            .broker
            .subagent_inactivity_timeout
            .seconds()
            .unwrap_or(SubagentInactivityTimeout::DEFAULT_SECONDS)
    },
    |input| {
        input
            .parse::<std::num::NonZeroU64>()
            .map(|seconds| seconds.get())
            .map_err(|_| "a positive whole number")
    },
    |seconds| format!("{seconds}s"),
    |seconds| SettingMutation::BrokerSubagentInactivityTimeout {
        value: Some(SubagentInactivityTimeout::Seconds(
            std::num::NonZeroU64::new(seconds).expect("validated positive interval"),
        )),
    },
);

const BROKER_MAX_CONCURRENT_SUBAGENTS_NUMERIC: NumericSettingChoice = NumericSettingChoice::new(
    "Subagents at once",
    |settings| u64::from(settings.broker.max_concurrent_subagents),
    validate_broker_cap,
    |count| count.to_string(),
    |count| SettingMutation::BrokerMaxConcurrentSubagents {
        value: Some(accepted_broker_cap(count)),
    },
);

/// Takes the whole number of cents a reader typed into the panel's numeric
/// editor for the least Lapse Penalty worth a scheduled Compaction — typed in
/// cents since the editor takes digits alone — refusing one that is no whole
/// number or lies past the most a threshold holds.
fn validate_penalty_threshold(value: &str) -> Result<u64, &'static str> {
    match value.parse::<u64>() {
        Ok(cents) if PenaltyThreshold::from_cents(cents).is_some() => Ok(cents),
        Err(error) if *error.kind() != IntErrorKind::PosOverflow => Err("a whole number of cents"),
        _ => Err("maximum: 100000000 cents"),
    }
}

const COMPACTION_SCHEDULED_MINIMUM_PENALTY_NUMERIC: NumericSettingChoice =
    NumericSettingChoice::new(
        "Minimum in cents",
        |settings| settings.compaction.scheduled.minimum_penalty.cents(),
        validate_penalty_threshold,
        |cents| format!("${}.{:02}", cents / 100, cents % 100),
        |cents| SettingMutation::CompactionScheduledMinimumPenalty {
            value: Some(
                PenaltyThreshold::from_cents(cents)
                    .expect("an accepted number of cents lies within a threshold's bound"),
            ),
        },
    );

impl SettingValues {
    /// The values the schema names, which is everything a Fixed Setting accepts
    /// and only part of what an Open one does. This is the list a client cycles
    /// and the list a diagnostic spells out.
    pub fn named(&self) -> &'static [SettingChoice] {
        match *self {
            Self::Fixed(choices) => choices,
            Self::Open { named, .. } => named,
        }
    }

    /// Where this Setting's unnamed values are chosen, if anywhere.
    fn chosen_at(&self) -> Option<SettingChoiceSurface> {
        match *self {
            Self::Fixed(_) => None,
            Self::Open { chosen_at, .. } => chosen_at,
        }
    }
}

/// One value a Setting can hold, and the mutation factory that pins it.
pub struct SettingChoice {
    /// The value as a Config Document spells it, which is also what the TUI
    /// shows: what the reader sees and what they would type are the same word.
    /// The spelling elides JSON's own quoting, so a string choice reads
    /// `folded` rather than `"folded"` and a boolean one reads `true`.
    pub value: &'static str,
    /// The value in words of Shaman's own, for a choice whose spelling is a
    /// Provider's native value rather than words a reader knows: each choice
    /// of an Approval Posture's Settings has them, and a Client may name the
    /// value by them beside its spelling. `None` reads the choice by its
    /// spelling alone. A Config Document, a Sidekick's Tools and a diagnostic
    /// always spell the value, and the TUI shows the spelling too.
    pub plain: Option<PlainWords>,
    /// Whether the value says nothing until there is another machine to choose,
    /// as one telling this machine's work from every other's does, so a
    /// settings panel offers it only then.
    pub needs_remote: bool,
    /// Builds the mutation that pins this value, even when it is the built-in default.
    pub build_mutation: fn() -> SettingMutation,
}

/// A choice's value named in words of Shaman's own, and what choosing it
/// means. Two choices meaning the same thing share their words, even where
/// they are two Providers' values: Claude's `dontAsk` and Codex's `never` both
/// read "Never ask".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlainWords {
    /// What the value is called, as a label: "Ask each time".
    pub words: &'static str,
    /// What the value does, in one line.
    pub meaning: &'static str,
}

impl SettingChoice {
    /// What a reader calls this choice: its plain words where it has them,
    /// and otherwise its spelling, which is how every choice without them has
    /// always read.
    pub fn words(&self) -> &'static str {
        self.plain.map_or(self.value, |plain| plain.words)
    }

    /// What choosing this value means, in one line, where the choice has
    /// plain words to say it with.
    pub fn meaning(&self) -> Option<&'static str> {
        self.plain.map(|plain| plain.meaning)
    }

    /// Builds the typed mutation for this choice. A function keeps the static
    /// schema able to name choices whose mutation owns data, such as a Theme
    /// name, without leaking or special-casing that Setting.
    pub fn mutation(&self) -> SettingMutation {
        (self.build_mutation)()
    }
}

impl SettingDescriptor {
    /// The named choice the effective settings hold for this Setting, or `None`
    /// when they hold a value the schema does not name — which is what an Open
    /// Setting reads as whenever it is holding one of the values only its own
    /// declaration could describe, and what a Fixed Setting that grew a value
    /// without growing a choice for it would read as. Either way a client shows
    /// it honestly rather than dying on the draw.
    pub fn effective(&self, settings: &EffectiveSettings) -> Option<&'static SettingChoice> {
        self.effective_index(settings)
            .map(|index| &self.values.named()[index])
    }

    /// What the value in force reads as, which is what a surface presenting the
    /// Setting draws: the named choice it is on, or an Open Setting's own
    /// spelling of a value the schema never named. `None` is a Fixed Setting
    /// holding a value outside its choices — a schema that fell behind its own
    /// types, which a client says rather than guesses at.
    pub fn spelling(&self, settings: &EffectiveSettings) -> Option<Cow<'static, str>> {
        if let Some(choice) = self.effective(settings) {
            return Some(Cow::Borrowed(choice.value));
        }
        match self.values {
            SettingValues::Fixed(_) => None,
            SettingValues::Open { spell, .. } => Some(Cow::Owned(spell(settings))),
        }
    }

    /// Whether a settings panel offers `choice`, given whether there is
    /// another machine than this one to choose. A choice that
    /// [needs one](SettingChoice::needs_remote) is left out without, save
    /// while it is the value in force: a Config Document may pin it
    /// regardless, and a row shows what it holds.
    pub fn offers(
        &self,
        choice: &SettingChoice,
        settings: &EffectiveSettings,
        offers_machines: bool,
    ) -> bool {
        offers_machines
            || !choice.needs_remote
            || self
                .effective(settings)
                .is_some_and(|held| held.value == choice.value)
    }

    /// The named choice one step on from the one in force, wrapping past the
    /// last, which is how a reader cycles a Setting through the values a panel
    /// [offers](Self::offers). A value the schema does not name has no
    /// neighbours, so the first choice is where the step lands instead.
    pub fn next_choice(
        &self,
        settings: &EffectiveSettings,
        offers_machines: bool,
    ) -> Option<&'static SettingChoice> {
        let named = self.values.named();
        let first = self
            .effective_index(settings)
            .map_or(0, |current| current + 1);
        (0..named.len())
            .map(|step| &named[(first + step) % named.len()])
            .find(|choice| self.offers(choice, settings, offers_machines))
    }

    /// What the values the schema does not name are, phrased to stand last in
    /// a list of accepted ones, with the length text is held to where they
    /// are text; nothing for a Setting whose every value is named.
    pub fn accepts_unnamed(&self) -> Option<Cow<'static, str>> {
        let SettingValues::Open { accepts, .. } = self.values else {
            return None;
        };
        Some(match self.chosen_at() {
            Some(SettingChoiceSurface::Text(text)) if text.single_line() => Cow::Owned(format!(
                "{accepts} (at most {}), or an empty string to clear",
                text.most()
            )),
            Some(SettingChoiceSurface::Text(text)) => {
                Cow::Owned(format!("{accepts} of at most {}", text.most()))
            }
            _ => Cow::Borrowed(accepts),
        })
    }

    /// The surface this Setting's unnamed values are chosen at, which is what a
    /// row acts on when a reader opens it.
    pub fn chosen_at(&self) -> Option<SettingChoiceSurface> {
        self.values.chosen_at()
    }

    /// The pin that would hold this Setting exactly where `settings` have it:
    /// the value in force, as the change that pins it. Reading a Setting's
    /// typed field back out as its own mutation is what lets a value in force
    /// be told apart from another, or spelled as a Config Document spells it.
    pub fn in_force(&self, settings: &EffectiveSettings) -> SettingMutation {
        in_force(&self.reset, settings)
    }

    /// The pin that would hold this Setting at its built-in default, which is
    /// what it holds wherever no Config Document pins it.
    pub fn built_in_default(&self) -> SettingMutation {
        self.in_force(&EffectiveSettings::default())
    }

    /// The named choice that is this Setting's built-in default, which a
    /// surface marks among its values; `None` for an Open Setting whose
    /// default is a value the schema does not name, which
    /// [`Self::default_spelling`] still reads.
    pub fn default_choice(&self) -> Option<&'static SettingChoice> {
        self.effective(&EffectiveSettings::default())
    }

    /// What the built-in default reads as, as [`Self::spelling`] reads the
    /// value in force.
    pub fn default_spelling(&self) -> Option<Cow<'static, str>> {
        self.spelling(&EffectiveSettings::default())
    }

    /// Whether `settings` hold this Setting at its built-in default, so a
    /// surface can say of a row that it differs from it.
    pub fn holds_default(&self, settings: &EffectiveSettings) -> bool {
        self.in_force(settings) == self.built_in_default()
    }

    fn effective_index(&self, settings: &EffectiveSettings) -> Option<usize> {
        self.values
            .named()
            .iter()
            .position(|choice| pins_effective_value(&choice.mutation(), settings))
    }
}

/// Whether a pin would leave the Setting exactly where the effective settings
/// already have it.
fn pins_effective_value(mutation: &SettingMutation, settings: &EffectiveSettings) -> bool {
    *mutation == in_force(mutation, settings)
}

/// The pin that would hold the Setting `mutation` targets exactly where the
/// effective settings have it, whatever value `mutation` itself carries: the
/// value in force, as a pin of it. Reading a Setting's typed field back out as
/// its own mutation is what lets the schema spell any value in force the way a
/// Config Document spells it, and take any value spelled so back in.
fn in_force(mutation: &SettingMutation, settings: &EffectiveSettings) -> SettingMutation {
    match mutation {
        SettingMutation::AppearanceTheme { .. } => SettingMutation::AppearanceTheme {
            value: Some(settings.appearance.theme.clone()),
        },
        SettingMutation::AppearanceMode { .. } => SettingMutation::AppearanceMode {
            value: Some(settings.appearance.mode),
        },
        SettingMutation::AppearanceLandingPage { .. } => SettingMutation::AppearanceLandingPage {
            value: Some(settings.appearance.landing_page),
        },
        SettingMutation::AppearanceShowIcons { .. } => SettingMutation::AppearanceShowIcons {
            value: Some(settings.appearance.show_icons),
        },
        SettingMutation::TextSelectionCopy { .. } => SettingMutation::TextSelectionCopy {
            value: Some(settings.text_selection.copy),
        },
        SettingMutation::TextSelectionPlainText { .. } => SettingMutation::TextSelectionPlainText {
            value: Some(settings.text_selection.plain_text),
        },
        SettingMutation::ComposerCollapsePastes { .. } => SettingMutation::ComposerCollapsePastes {
            value: Some(settings.composer.collapse_pastes),
        },
        SettingMutation::TranscriptDefaultFoldPosture { .. } => {
            SettingMutation::TranscriptDefaultFoldPosture {
                value: Some(settings.transcript.default_fold_posture),
            }
        }
        SettingMutation::TranscriptGroups { .. } => SettingMutation::TranscriptGroups {
            value: Some(settings.transcript.groups),
        },
        SettingMutation::TranscriptReasoningVisibility { .. } => {
            SettingMutation::TranscriptReasoningVisibility {
                value: Some(settings.transcript.reasoning_visibility),
            }
        }
        SettingMutation::TranscriptToolCallVisibility { .. } => {
            SettingMutation::TranscriptToolCallVisibility {
                value: Some(settings.transcript.tool_call_visibility),
            }
        }
        SettingMutation::TranscriptCommandAutoExpand { .. } => {
            SettingMutation::TranscriptCommandAutoExpand {
                value: Some(settings.transcript.command_auto_expand),
            }
        }
        SettingMutation::TranscriptImagePreviews { .. } => {
            SettingMutation::TranscriptImagePreviews {
                value: Some(settings.transcript.image_previews),
            }
        }
        SettingMutation::TranscriptCompactProgress { .. } => {
            SettingMutation::TranscriptCompactProgress {
                value: Some(settings.transcript.compact_progress),
            }
        }
        SettingMutation::SessionContentWidth { .. } => SettingMutation::SessionContentWidth {
            value: Some(settings.session.content_width),
        },
        SettingMutation::DerivationErrand { .. } => SettingMutation::DerivationErrand {
            value: Some(settings.derivation.errand.clone()),
        },
        SettingMutation::SidebarInitialVisibility { .. } => {
            SettingMutation::SidebarInitialVisibility {
                value: Some(settings.sidebar.initial_visibility),
            }
        }
        SettingMutation::SidebarInitialWidth { .. } => SettingMutation::SidebarInitialWidth {
            value: Some(settings.sidebar.initial_width),
        },
        SettingMutation::SidebarInitialScope { .. } => SettingMutation::SidebarInitialScope {
            value: Some(settings.sidebar.initial_scope),
        },
        SettingMutation::SidebarAutoSettle { .. } => SettingMutation::SidebarAutoSettle {
            value: Some(settings.sidebar.auto_settle),
        },
        SettingMutation::SidebarRowDensity { .. } => SettingMutation::SidebarRowDensity {
            value: Some(settings.sidebar.row_density),
        },
        SettingMutation::AsideInitialVisibility { .. } => SettingMutation::AsideInitialVisibility {
            value: Some(settings.aside.initial_visibility),
        },
        SettingMutation::AsideInitialWidth { .. } => SettingMutation::AsideInitialWidth {
            value: Some(settings.aside.initial_width),
        },
        SettingMutation::NotificationsEvents { .. } => SettingMutation::NotificationsEvents {
            value: Some(settings.notifications.events),
        },
        SettingMutation::WorktreeAutoReclaim { .. } => SettingMutation::WorktreeAutoReclaim {
            value: Some(settings.worktree.auto_reclaim),
        },
        SettingMutation::WorktreeAfterCreation { .. } => SettingMutation::WorktreeAfterCreation {
            value: Some(settings.worktree.after_creation),
        },
        SettingMutation::WorktreeNewForIssues { .. } => SettingMutation::WorktreeNewForIssues {
            value: Some(settings.worktree.new_for_issues),
        },
        SettingMutation::SourceControlWritingStyle { .. } => {
            SettingMutation::SourceControlWritingStyle {
                value: Some(settings.source_control.writing_style),
            }
        }
        SettingMutation::SourceControlWritingStyleInstructions { .. } => {
            SettingMutation::SourceControlWritingStyleInstructions {
                value: Some(settings.source_control.writing_style_instructions.clone()),
            }
        }
        SettingMutation::WorkspaceRoots { .. } => SettingMutation::WorkspaceRoots {
            value: Some(settings.workspace.roots.clone()),
        },
        SettingMutation::ServingRelays { .. } => SettingMutation::ServingRelays {
            value: Some(settings.serving.relays.clone()),
        },
        SettingMutation::ServingHostnames { .. } => SettingMutation::ServingHostnames {
            value: Some(settings.serving.hostnames.clone()),
        },
        SettingMutation::ServingDiscovery { .. } => SettingMutation::ServingDiscovery {
            value: Some(settings.serving.discovery),
        },
        SettingMutation::NetworkMapTailscale { .. } => SettingMutation::NetworkMapTailscale {
            value: Some(settings.network_map.tailscale),
        },
        SettingMutation::ForgeHosts { .. } => SettingMutation::ForgeHosts {
            value: Some(settings.forge.hosts.clone()),
        },
        SettingMutation::ProviderCodexEnabled { .. } => SettingMutation::ProviderCodexEnabled {
            value: Some(settings.provider.codex.enabled),
        },
        SettingMutation::ProviderCodexReasoningSummary { .. } => {
            SettingMutation::ProviderCodexReasoningSummary {
                value: Some(settings.provider.codex.reasoning_summary),
            }
        }
        SettingMutation::ProviderCodexApprovalPolicy { .. } => {
            SettingMutation::ProviderCodexApprovalPolicy {
                value: Some(settings.provider.codex.approval_policy),
            }
        }
        SettingMutation::ProviderCodexSandboxMode { .. } => {
            SettingMutation::ProviderCodexSandboxMode {
                value: Some(settings.provider.codex.sandbox_mode),
            }
        }
        SettingMutation::ProviderCopilotEnabled { .. } => SettingMutation::ProviderCopilotEnabled {
            value: Some(settings.provider.copilot.enabled),
        },
        SettingMutation::ProviderCopilotPermissions { .. } => {
            SettingMutation::ProviderCopilotPermissions {
                value: Some(settings.provider.copilot.permissions),
            }
        }
        SettingMutation::ProviderCopilotFusionTiers { .. } => {
            SettingMutation::ProviderCopilotFusionTiers {
                value: Some(settings.provider.copilot.fusion_tiers),
            }
        }
        SettingMutation::ProviderClaudeEnabled { .. } => SettingMutation::ProviderClaudeEnabled {
            value: Some(settings.provider.claude.enabled),
        },
        SettingMutation::ProviderClaudePermissionMode { .. } => {
            SettingMutation::ProviderClaudePermissionMode {
                value: Some(settings.provider.claude.permission_mode),
            }
        }
        SettingMutation::ProviderAcp { provider, pin } => {
            pin.setting().in_force(provider, settings)
        }
        SettingMutation::ServingEnabled { .. } => SettingMutation::ServingEnabled {
            value: Some(settings.serving.enabled),
        },
        SettingMutation::ServingListener { .. } => SettingMutation::ServingListener {
            value: Some(settings.serving.listener),
        },
        SettingMutation::ServingPort { .. } => SettingMutation::ServingPort {
            value: Some(settings.serving.port),
        },
        SettingMutation::ServingUdpPort { .. } => SettingMutation::ServingUdpPort {
            value: Some(settings.serving.udp_port),
        },
        SettingMutation::ServingBindAddress { .. } => SettingMutation::ServingBindAddress {
            value: Some(settings.serving.bind_address),
        },
        SettingMutation::ServerDescription { .. } => SettingMutation::ServerDescription {
            value: Some(settings.server.description.clone()),
        },
        SettingMutation::BrokerEnabled { .. } => SettingMutation::BrokerEnabled {
            value: Some(settings.broker.enabled),
        },
        SettingMutation::BrokerCrossWorkspaceSubagents { .. } => {
            SettingMutation::BrokerCrossWorkspaceSubagents {
                value: Some(settings.broker.cross_workspace_subagents),
            }
        }
        SettingMutation::BrokerForgeWrites { .. } => SettingMutation::BrokerForgeWrites {
            value: Some(settings.broker.forge_writes),
        },
        SettingMutation::BrokerMaxDepth { .. } => SettingMutation::BrokerMaxDepth {
            value: Some(settings.broker.max_depth),
        },
        SettingMutation::BrokerSubagentInactivityTimeout { .. } => {
            SettingMutation::BrokerSubagentInactivityTimeout {
                value: Some(settings.broker.subagent_inactivity_timeout),
            }
        }
        SettingMutation::BrokerMaxConcurrentSubagents { .. } => {
            SettingMutation::BrokerMaxConcurrentSubagents {
                value: Some(settings.broker.max_concurrent_subagents),
            }
        }
        SettingMutation::CompactionScheduledEnabled { .. } => {
            SettingMutation::CompactionScheduledEnabled {
                value: Some(settings.compaction.scheduled.enabled),
            }
        }
        SettingMutation::CompactionScheduledMinimumPenalty { .. } => {
            SettingMutation::CompactionScheduledMinimumPenalty {
                value: Some(settings.compaction.scheduled.minimum_penalty),
            }
        }
        SettingMutation::CompactionScheduledSessions { .. } => {
            SettingMutation::CompactionScheduledSessions {
                value: Some(settings.compaction.scheduled.sessions),
            }
        }
        SettingMutation::UpdatesMode { .. } => SettingMutation::UpdatesMode {
            value: Some(settings.updates.mode),
        },
        SettingMutation::InteractivePairing { .. } => SettingMutation::InteractivePairing {
            value: Some(settings.interactive_pairing),
        },
        SettingMutation::VisualsPreviewBrowser { .. } => SettingMutation::VisualsPreviewBrowser {
            value: Some(settings.visuals.preview_browser),
        },
        SettingMutation::VisualsDisplay { .. } => SettingMutation::VisualsDisplay {
            value: Some(settings.visuals.display),
        },
    }
}

/// Every defined Setting. Each Client's settings surface, the Server's loader,
/// and future overlays all read this one table: a Setting arrives as its typed
/// field on [`EffectiveSettings`], its entry here, the [`SettingMutation`]
/// variant through which a client edits it, and what the Server declares of it
/// by that variant — the key each of them spells is a constant in [`keys`], so
/// none of them can drift apart.
pub const SCHEMA: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: APPEARANCE_THEME,
        label: "Theme",
        description: "The theme every open view is painted in",
        group: SettingGroup::Appearance,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "system",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceTheme {
                    value: Some("system".to_owned()),
                },
            }],
            accepts: "a theme name",
            spell: |settings| settings.appearance.theme.clone(),
            chosen_at: Some(SettingChoiceSurface::Theme {
                current: |settings| settings.appearance.theme.clone(),
                pin: |theme| SettingMutation::AppearanceTheme { value: Some(theme) },
            }),
        },
        reset: SettingMutation::AppearanceTheme { value: None },
    },
    SettingDescriptor {
        key: APPEARANCE_MODE,
        label: "Mode",
        description: "Whether themes follow the terminal in the TUI and the system in the desktop app, or use a dark or light variant",
        group: SettingGroup::Appearance,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "system",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceMode {
                    value: Some(AppearanceMode::System),
                },
            },
            SettingChoice {
                value: "dark",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceMode {
                    value: Some(AppearanceMode::Dark),
                },
            },
            SettingChoice {
                value: "light",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceMode {
                    value: Some(AppearanceMode::Light),
                },
            },
        ]),
        reset: SettingMutation::AppearanceMode { value: None },
    },
    SettingDescriptor {
        key: APPEARANCE_LANDING_PAGE,
        label: "Landing page",
        description: "Minimal shows the composer alone; Fancy adds the Shaman logo",
        group: SettingGroup::Appearance,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "Minimal",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceLandingPage {
                    value: Some(LandingPage::Minimal),
                },
            },
            SettingChoice {
                value: "Fancy",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceLandingPage {
                    value: Some(LandingPage::Fancy),
                },
            },
        ]),
        reset: SettingMutation::AppearanceLandingPage { value: None },
    },
    SettingDescriptor {
        key: APPEARANCE_SHOW_ICONS,
        label: "Show icons",
        description: "Show Nerd Font icons. Requires a Nerd Font in your terminal.",
        group: SettingGroup::Appearance,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceShowIcons { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AppearanceShowIcons { value: Some(true) },
            },
        ]),
        reset: SettingMutation::AppearanceShowIcons { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_DEFAULT_FOLD_POSTURE,
        label: "Default fold posture",
        description: "How a session view opens: folded to its markers, or expanded in full",
        group: SettingGroup::Transcript,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "folded",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptDefaultFoldPosture {
                    value: Some(FoldPosture::Folded),
                },
            },
            SettingChoice {
                value: "expanded",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptDefaultFoldPosture {
                    value: Some(FoldPosture::Expanded),
                },
            },
        ]),
        reset: SettingMutation::TranscriptDefaultFoldPosture { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_GROUPS,
        label: "Groups",
        description: "How a session view opens its groups of work (commands, tool calls, and edits) and of reasoning: collapsed, expanded, or not grouped at all",
        group: SettingGroup::Transcript,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "collapsed",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptGroups {
                    value: Some(GroupPosture::Collapsed),
                },
            },
            SettingChoice {
                value: "expanded",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptGroups {
                    value: Some(GroupPosture::Expanded),
                },
            },
            SettingChoice {
                value: "off",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptGroups {
                    value: Some(GroupPosture::Off),
                },
            },
        ]),
        reset: SettingMutation::TranscriptGroups { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_REASONING_VISIBILITY,
        label: "Reasoning visibility",
        description: "Whether a transcript hides reasoning or draws it",
        group: SettingGroup::Transcript,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "hidden",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptReasoningVisibility {
                    value: Some(ReasoningVisibility::Hidden),
                },
            },
            SettingChoice {
                value: "shown",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptReasoningVisibility {
                    value: Some(ReasoningVisibility::Shown),
                },
            },
        ]),
        reset: SettingMutation::TranscriptReasoningVisibility { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_TOOL_CALL_VISIBILITY,
        label: "Tool call visibility",
        description: "Whether a transcript draws tool calls or hides them",
        group: SettingGroup::Transcript,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "shown",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptToolCallVisibility {
                    value: Some(ToolCallVisibility::Shown),
                },
            },
            SettingChoice {
                value: "hidden",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptToolCallVisibility {
                    value: Some(ToolCallVisibility::Hidden),
                },
            },
        ]),
        reset: SettingMutation::TranscriptToolCallVisibility { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_COMMAND_AUTO_EXPAND,
        label: "Command auto-expansion",
        description: "When an Active command or tool call grows into its live output tail, if it is not hidden in a collapsed group",
        group: SettingGroup::Transcript,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[SettingChoice {
                // This is the named off choice. A SettingChoice shows the
                // Config Document spelling, which is the boolean `false` the
                // Setting accepts rather than a second string spelling.
                value: "false",
                plain: Some(PlainWords {
                    words: "Off",
                    meaning: "Leaves running commands and tool calls folded until you expand them",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptCommandAutoExpand {
                    value: Some(CommandAutoExpand::Off),
                },
            }],
            accepts: "a whole number of milliseconds",
            spell: |settings| match settings.transcript.command_auto_expand {
                CommandAutoExpand::Off => "false".to_owned(),
                CommandAutoExpand::AfterMillis(milliseconds) => {
                    COMMAND_AUTO_EXPAND_NUMERIC.spell(milliseconds)
                }
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(COMMAND_AUTO_EXPAND_NUMERIC)),
        },
        reset: SettingMutation::TranscriptCommandAutoExpand { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_IMAGE_PREVIEWS,
        label: "Image previews",
        description: "Whether the TUI draws an image attachment as a picture where its terminal can draw one",
        group: SettingGroup::Transcript,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptImagePreviews { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptImagePreviews { value: Some(false) },
            },
        ]),
        reset: SettingMutation::TranscriptImagePreviews { value: None },
    },
    SettingDescriptor {
        key: TRANSCRIPT_COMPACT_PROGRESS,
        label: "Compact progress",
        description: "Show the current action and latest reply while working. Turn off to show the full transcript as it grows",
        group: SettingGroup::Transcript,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptCompactProgress { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TranscriptCompactProgress {
                    value: Some(false),
                },
            },
        ]),
        reset: SettingMutation::TranscriptCompactProgress { value: None },
    },
    SettingDescriptor {
        key: VISUALS_DISPLAY,
        label: "Visual display",
        description: "Whether published HTML visuals in the transcript start interactively, wait for activation, or stay static stills",
        group: SettingGroup::Transcript,
        scope: SettingScope::DESKTOP,
        sidekick: SidekickAccess::ReadOnly {
            why: "whether interactive HTML visuals run page scripts automatically on this device \
                  is the user's alone to choose",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "interactive",
                plain: Some(PlainWords {
                    words: "Interactive",
                    meaning: "Load visible published HTML visuals as live interactive pages \
                              automatically",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::VisualsDisplay {
                    value: Some(VisualDisplayMode::Interactive),
                },
            },
            SettingChoice {
                value: "on_demand",
                plain: Some(PlainWords {
                    words: "On demand",
                    meaning: "Show the still preview until you activate a visual",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::VisualsDisplay {
                    value: Some(VisualDisplayMode::OnDemand),
                },
            },
            SettingChoice {
                value: "static",
                plain: Some(PlainWords {
                    words: "Static",
                    meaning: "Keep the still preview and run no page scripts",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::VisualsDisplay {
                    value: Some(VisualDisplayMode::Static),
                },
            },
        ]),
        reset: SettingMutation::VisualsDisplay { value: None },
    },
    SettingDescriptor {
        key: SESSION_CONTENT_WIDTH,
        label: "Session content width",
        description: "Whether the session content column fills the terminal or has a maximum",
        group: SettingGroup::General,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "fill",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SessionContentWidth {
                    value: Some(SessionContentWidth::Fill),
                },
            }],
            accepts: "an integer of at least 50",
            spell: |settings| match settings.session.content_width {
                SessionContentWidth::Fill => "fill".to_owned(),
                SessionContentWidth::Maximum(maximum) => {
                    SESSION_CONTENT_WIDTH_NUMERIC.spell(maximum)
                }
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(SESSION_CONTENT_WIDTH_NUMERIC)),
        },
        reset: SettingMutation::SessionContentWidth { value: None },
    },
    SettingDescriptor {
        key: DERIVATION_ERRAND,
        label: "Title, icon, and branch derivation",
        description: "Which agent selection derives a session's title, a workspace's icon, and a new managed worktree's branch name, if any",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[
                SettingChoice {
                    value: "session",
                    plain: None,
                    needs_remote: false,
                    build_mutation: || SettingMutation::DerivationErrand {
                        value: Some(DerivationErrand::FollowSession),
                    },
                },
                SettingChoice {
                    value: "off",
                    plain: None,
                    needs_remote: false,
                    build_mutation: || SettingMutation::DerivationErrand {
                        value: Some(DerivationErrand::Off),
                    },
                },
            ],
            accepts: "an agent selection",
            spell: |settings| {
                let errand = &settings.derivation.errand;
                match errand {
                    // The pin's own Model, not the one an Errand would resolve
                    // to: a row reports the choice the reader made, and what a
                    // live catalog makes of it is the Errand's business.
                    DerivationErrand::Pinned(selection) => {
                        format!("{} · {}", selection.provider, selection.model)
                    }
                    // Every other value spells itself the way a reader would
                    // have typed it, read off the one place those words are
                    // written down rather than repeated here.
                    DerivationErrand::FollowSession | DerivationErrand::Off => errand
                        .named()
                        .expect("every value but a pinned selection has a word")
                        .to_owned(),
                }
            },
            chosen_at: Some(SettingChoiceSurface::AgentSelection {
                current: |settings| match &settings.derivation.errand {
                    DerivationErrand::Pinned(selection) => Some(selection.clone()),
                    DerivationErrand::FollowSession | DerivationErrand::Off => None,
                },
                pin: |selection| SettingMutation::DerivationErrand {
                    value: Some(DerivationErrand::Pinned(selection)),
                },
            }),
        },
        reset: SettingMutation::DerivationErrand { value: None },
    },
    SettingDescriptor {
        key: SIDEBAR_INITIAL_VISIBILITY,
        label: "Sidebar at launch",
        description: "Whether a client opens with the sidebar beside its main view",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "shown",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarInitialVisibility {
                    value: Some(SidebarVisibility::Shown),
                },
            },
            SettingChoice {
                value: "hidden",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarInitialVisibility {
                    value: Some(SidebarVisibility::Hidden),
                },
            },
        ]),
        reset: SettingMutation::SidebarInitialVisibility { value: None },
    },
    SettingDescriptor {
        key: SIDEBAR_INITIAL_WIDTH,
        label: "Sidebar width at launch",
        description: "How many columns wide a TUI's sidebar opens",
        group: SettingGroup::General,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "an integer of at least 24",
            spell: |settings| SIDEBAR_INITIAL_WIDTH_NUMERIC.spell(settings.sidebar.initial_width),
            chosen_at: Some(SettingChoiceSurface::Numeric(SIDEBAR_INITIAL_WIDTH_NUMERIC)),
        },
        reset: SettingMutation::SidebarInitialWidth { value: None },
    },
    SettingDescriptor {
        key: SIDEBAR_INITIAL_SCOPE,
        label: "Sidebar scope at launch",
        description: "Which workspaces a client's sidebar lists when it opens",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "all_workspaces",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarInitialScope {
                    value: Some(SidebarScope::AllWorkspaces),
                },
            },
            SettingChoice {
                value: "this_machine",
                plain: None,
                needs_remote: true,
                build_mutation: || SettingMutation::SidebarInitialScope {
                    value: Some(SidebarScope::ThisMachine),
                },
            },
            SettingChoice {
                value: "current_workspace",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarInitialScope {
                    value: Some(SidebarScope::CurrentWorkspace),
                },
            },
        ]),
        reset: SettingMutation::SidebarInitialScope { value: None },
    },
    SettingDescriptor {
        key: SIDEBAR_ROW_DENSITY,
        label: "Sidebar row density",
        description: "How many lines an active session's row takes: three, two or one",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "detailed",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Detailed),
                },
            },
            SettingChoice {
                value: "balanced",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Balanced),
                },
            },
            SettingChoice {
                value: "compact",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarRowDensity {
                    value: Some(SidebarRowDensity::Compact),
                },
            },
        ]),
        reset: SettingMutation::SidebarRowDensity { value: None },
    },
    SettingDescriptor {
        key: SIDEBAR_AUTO_SETTLE,
        label: "Settle idle sessions",
        description: "Whether a session settles itself once it has been left alone long enough",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        // One Setting rather than an enablement beside a threshold, per ADR
        // 0012: the pair would admit a threshold pinned beside the `off` that
        // makes it mean nothing, and the scalar cannot be read two ways.
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "off",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::SidebarAutoSettle {
                    value: Some(AutoSettle::Off),
                },
            }],
            accepts: "a whole number of days, at least 1",
            spell: |settings| match settings.sidebar.auto_settle {
                AutoSettle::Off => "off".to_owned(),
                AutoSettle::Idle(days) => SIDEBAR_AUTO_SETTLE_NUMERIC.spell(days),
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(SIDEBAR_AUTO_SETTLE_NUMERIC)),
        },
        reset: SettingMutation::SidebarAutoSettle { value: None },
    },
    SettingDescriptor {
        key: ASIDE_INITIAL_VISIBILITY,
        label: "Aside at launch",
        description: "Whether a client opens a session with the aside beside its main view",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "shown",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AsideInitialVisibility {
                    value: Some(AsideVisibility::Shown),
                },
            },
            SettingChoice {
                value: "hidden",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::AsideInitialVisibility {
                    value: Some(AsideVisibility::Hidden),
                },
            },
        ]),
        reset: SettingMutation::AsideInitialVisibility { value: None },
    },
    SettingDescriptor {
        key: ASIDE_INITIAL_WIDTH,
        label: "Aside width at launch",
        description: "How many columns wide a TUI's aside opens",
        group: SettingGroup::General,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "an integer of at least 24",
            spell: |settings| ASIDE_INITIAL_WIDTH_NUMERIC.spell(settings.aside.initial_width),
            chosen_at: Some(SettingChoiceSurface::Numeric(ASIDE_INITIAL_WIDTH_NUMERIC)),
        },
        reset: SettingMutation::AsideInitialWidth { value: None },
    },
    // Each Provider's Enablement is ordered immediately before that Provider's
    // other Settings, which is the order the loader's diagnostics and this
    // table itself read in; the settings panel presents Enablement on the
    // Provider's own row rather than in this order.
    SettingDescriptor {
        key: TEXT_SELECTION_COPY,
        label: "Copy text selection",
        description: "Copy when a drag ends, or manually with Ctrl+C or right-click",
        group: SettingGroup::General,
        scope: SettingScope::TUI,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "release",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TextSelectionCopy {
                    value: Some(TextSelectionCopy::Release),
                },
            },
            SettingChoice {
                value: "manual",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TextSelectionCopy {
                    value: Some(TextSelectionCopy::Manual),
                },
            },
        ]),
        reset: SettingMutation::TextSelectionCopy { value: None },
    },
    SettingDescriptor {
        key: TEXT_SELECTION_PLAIN_TEXT,
        label: "Copy as plain text",
        description: "What a text-only paste of several blocks holds: the words shown, or Markdown",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "visible",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TextSelectionPlainText {
                    value: Some(TextSelectionPlainText::Visible),
                },
            },
            SettingChoice {
                value: "markdown",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::TextSelectionPlainText {
                    value: Some(TextSelectionPlainText::Markdown),
                },
            },
        ]),
        reset: SettingMutation::TextSelectionPlainText { value: None },
    },
    SettingDescriptor {
        key: COMPOSER_COLLAPSE_PASTES,
        label: "Collapse large pastes",
        description: "Whether a large paste stands in the composer as a label such as [Paste 1: 12 lines] until the prompt is sent",
        group: SettingGroup::General,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ComposerCollapsePastes { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ComposerCollapsePastes { value: Some(false) },
            },
        ]),
        reset: SettingMutation::ComposerCollapsePastes { value: None },
    },
    SettingDescriptor {
        key: NOTIFICATIONS_EVENTS,
        label: "Notifications",
        description: "What raises a notification: a session needing you, failing or finishing; the first two alone; or none",
        group: SettingGroup::General,
        scope: SettingScope::DESKTOP,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "all",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::NotificationsEvents {
                    value: Some(NotificationEvents::All),
                },
            },
            SettingChoice {
                value: "attention",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::NotificationsEvents {
                    value: Some(NotificationEvents::Attention),
                },
            },
            SettingChoice {
                value: "none",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::NotificationsEvents {
                    value: Some(NotificationEvents::None),
                },
            },
        ]),
        reset: SettingMutation::NotificationsEvents { value: None },
    },
    SettingDescriptor {
        key: WORKTREE_AUTO_RECLAIM,
        label: "Reclaim managed worktrees",
        description: "Reclaim unused managed worktrees automatically",
        group: SettingGroup::SourceControl,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "turning it on lets Shaman remove worktrees, ignored files and all, which no \
                  later change can undo",
        },
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "off",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::WorktreeAutoReclaim {
                    value: Some(AutoReclaim::Off),
                },
            }],
            accepts: "a whole number of days, at least 1",
            spell: |settings| match settings.worktree.auto_reclaim {
                AutoReclaim::Off => "off".to_owned(),
                AutoReclaim::AfterDays(days) => WORKTREE_AUTO_RECLAIM_NUMERIC.spell(days),
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(WORKTREE_AUTO_RECLAIM_NUMERIC)),
        },
        reset: SettingMutation::WorktreeAutoReclaim { value: None },
    },
    SettingDescriptor {
        key: WORKTREE_AFTER_CREATION,
        label: "After creating a worktree",
        description: "Return the landing to where it stood, or stay in the worktree created on submit",
        group: SettingGroup::SourceControl,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "return",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::WorktreeAfterCreation {
                    value: Some(AfterWorktreeCreation::Return),
                },
            },
            SettingChoice {
                value: "stay",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::WorktreeAfterCreation {
                    value: Some(AfterWorktreeCreation::Stay),
                },
            },
        ]),
        reset: SettingMutation::WorktreeAfterCreation { value: None },
    },
    SettingDescriptor {
        key: WORKTREE_NEW_FOR_ISSUES,
        label: "New worktree for issues",
        description: "Default to creating a new worktree when starting a session from an issue",
        group: SettingGroup::SourceControl,
        scope: SettingScope::EVERY_CLIENT,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::WorktreeNewForIssues { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::WorktreeNewForIssues { value: Some(true) },
            },
        ]),
        reset: SettingMutation::WorktreeNewForIssues { value: None },
    },
    SettingDescriptor {
        key: WORKSPACE_ROOTS,
        label: "Workspace roots",
        description: "The directories your work lives in, each an absolute path or one beginning with ~",
        group: SettingGroup::SourceControl,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "the workspace roots bound where a sidekick may write",
        },
        values: SettingValues::Open {
            named: &[],
            accepts: "a list of absolute paths or paths beginning with ~",
            spell: |settings| match settings.workspace.roots.as_slice() {
                [] => "none".to_owned(),
                roots => roots.join(", "),
            },
            chosen_at: Some(SettingChoiceSurface::TextList(WORKSPACE_ROOTS_LIST)),
        },
        reset: SettingMutation::WorkspaceRoots { value: None },
    },
    SettingDescriptor {
        key: SOURCE_CONTROL_WRITING_STYLE,
        label: "Writing style",
        description: "What the commit messages and pull requests written for you follow",
        group: SettingGroup::SourceControl,
        scope: SettingScope::Server,
        sidekick: WRITING_STYLE_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "repositoryConventions",
                plain: Some(PlainWords {
                    words: "Repository conventions",
                    meaning: "Read as the repository's recent commits do",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::SourceControlWritingStyle {
                    value: Some(WritingStyle::RepositoryConventions),
                },
            },
            SettingChoice {
                value: "conventionalCommits",
                plain: Some(PlainWords {
                    words: "Conventional Commits",
                    meaning: "Begin with a type such as feat or fix, as Conventional Commits says",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::SourceControlWritingStyle {
                    value: Some(WritingStyle::ConventionalCommits),
                },
            },
            SettingChoice {
                value: "customInstructions",
                plain: Some(PlainWords {
                    words: "Custom instructions",
                    meaning: "Follow the writing instructions you set",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::SourceControlWritingStyle {
                    value: Some(WritingStyle::CustomInstructions),
                },
            },
        ]),
        reset: SettingMutation::SourceControlWritingStyle { value: None },
    },
    SettingDescriptor {
        key: SOURCE_CONTROL_WRITING_STYLE_INSTRUCTIONS,
        label: "Writing instructions",
        description: "Your own words on how commit messages and pull requests should read",
        group: SettingGroup::SourceControl,
        scope: SettingScope::Server,
        sidekick: WRITING_STYLE_ACCESS,
        values: SettingValues::Open {
            named: &[],
            accepts: "text",
            spell: |settings| {
                let text = settings.source_control.writing_style_instructions.trim();
                let mut lines = text.lines();
                match (lines.next(), lines.next()) {
                    (None, _) => "none".to_owned(),
                    (Some(line), None) => line.to_owned(),
                    (Some(line), Some(_)) => format!("{} …", line.trim_end()),
                }
            },
            chosen_at: Some(SettingChoiceSurface::Text(WRITING_STYLE_INSTRUCTIONS_TEXT)),
        },
        reset: SettingMutation::SourceControlWritingStyleInstructions { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_CODEX_ENABLED,
        label: "Codex provider",
        description: "Whether Shaman offers Codex, or leaves it entirely alone",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexEnabled { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexEnabled { value: Some(false) },
            },
        ]),
        reset: SettingMutation::ProviderCodexEnabled { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_CODEX_REASONING_SUMMARY,
        // A Provider-scoped Setting is read under the Provider it configures,
        // which names it, so the label names the Setting alone.
        label: "Reasoning summary",
        description: "How much reasoning summary detail each turn asks Codex for",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "auto",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexReasoningSummary {
                    value: Some(ReasoningSummaryDetail::Auto),
                },
            },
            SettingChoice {
                value: "concise",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexReasoningSummary {
                    value: Some(ReasoningSummaryDetail::Concise),
                },
            },
            SettingChoice {
                value: "detailed",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexReasoningSummary {
                    value: Some(ReasoningSummaryDetail::Detailed),
                },
            },
            SettingChoice {
                value: "none",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexReasoningSummary {
                    value: Some(ReasoningSummaryDetail::None),
                },
            },
        ]),
        reset: SettingMutation::ProviderCodexReasoningSummary { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_CODEX_APPROVAL_POLICY,
        label: "Approval policy",
        description: "When Codex asks before running a tool",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: APPROVAL_POSTURE_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "untrusted",
                plain: Some(PlainWords {
                    words: "Ask each time",
                    meaning: "Asks before every command and every edit, unless a Codex rule allows it",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexApprovalPolicy {
                    value: Some(CodexApprovalPolicy::Untrusted),
                },
            },
            SettingChoice {
                value: "on-request",
                plain: Some(PlainWords {
                    words: "Ask when needed",
                    meaning: "Works inside the sandbox unasked, and asks when the agent wants out of it",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexApprovalPolicy {
                    value: Some(CodexApprovalPolicy::OnRequest),
                },
            },
            SettingChoice {
                value: "never",
                plain: Some(PlainWords {
                    words: "Never ask",
                    meaning: "Asks nothing, and refuses what the sandbox stops",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexApprovalPolicy {
                    value: Some(CodexApprovalPolicy::Never),
                },
            },
        ]),
        reset: SettingMutation::ProviderCodexApprovalPolicy { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_CODEX_SANDBOX_MODE,
        label: "Sandbox mode",
        description: "What Codex may access without an approval",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: APPROVAL_POSTURE_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "read-only",
                plain: Some(PlainWords {
                    words: "Read only",
                    meaning: "Unasked work reads anywhere and writes nothing, with no network",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexSandboxMode {
                    value: Some(CodexSandboxMode::ReadOnly),
                },
            },
            SettingChoice {
                value: "workspace-write",
                plain: Some(PlainWords {
                    words: "Write in workspace",
                    meaning: "Unasked work writes in the session's directory and temp directories, with no network",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexSandboxMode {
                    value: Some(CodexSandboxMode::WorkspaceWrite),
                },
            },
            SettingChoice {
                value: "danger-full-access",
                plain: Some(PlainWords {
                    words: "Full access",
                    meaning: "No sandbox: reads and writes anywhere, network included",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCodexSandboxMode {
                    value: Some(CodexSandboxMode::DangerFullAccess),
                },
            },
        ]),
        reset: SettingMutation::ProviderCodexSandboxMode { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_COPILOT_ENABLED,
        label: "Copilot provider",
        description: "Whether Shaman offers Copilot, or leaves it entirely alone",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotEnabled { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotEnabled { value: Some(false) },
            },
        ]),
        reset: SettingMutation::ProviderCopilotEnabled { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_COPILOT_PERMISSIONS,
        label: "Permissions",
        description: "When Copilot asks before using a tool",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: APPROVAL_POSTURE_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "ask",
                plain: Some(PlainWords {
                    words: "Ask each time",
                    meaning: "Asks before each kind of tool use, reads and fetches included",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotPermissions {
                    value: Some(CopilotPermissions::Ask),
                },
            },
            SettingChoice {
                value: "auto",
                plain: Some(PlainWords {
                    words: "Auto",
                    meaning: "Copilot's judge passes what it recommends and asks about the rest",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotPermissions {
                    value: Some(CopilotPermissions::Auto),
                },
            },
            SettingChoice {
                value: "allowAll",
                plain: Some(PlainWords {
                    words: "Allow everything",
                    meaning: "Asks nothing, unless your organisation requires a person's decision",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotPermissions {
                    value: Some(CopilotPermissions::AllowAll),
                },
            },
        ]),
        reset: SettingMutation::ProviderCopilotPermissions { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_CLAUDE_ENABLED,
        label: "Claude provider",
        description: "Whether Shaman offers Claude, or leaves it entirely alone",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudeEnabled { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudeEnabled { value: Some(false) },
            },
        ]),
        reset: SettingMutation::ProviderClaudeEnabled { value: None },
    },
    SettingDescriptor {
        key: PROVIDER_CLAUDE_PERMISSION_MODE,
        label: "Permission mode",
        description: "When Claude asks before using a tool",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: APPROVAL_POSTURE_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "default",
                plain: Some(PlainWords {
                    words: "Ask each time",
                    meaning: "Asks before an edit, a command that changes anything, or a fetch from the network",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudePermissionMode {
                    value: Some(ClaudePermissionMode::Default),
                },
            },
            SettingChoice {
                value: "acceptEdits",
                plain: Some(PlainWords {
                    words: "Accept edits",
                    meaning: "Edits, moves and deletes files in the working directory unasked; asks before other commands",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudePermissionMode {
                    value: Some(ClaudePermissionMode::AcceptEdits),
                },
            },
            SettingChoice {
                value: "dontAsk",
                plain: Some(PlainWords {
                    words: "Never ask",
                    meaning: "Asks nothing, and refuses what it would have asked about",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudePermissionMode {
                    value: Some(ClaudePermissionMode::DontAsk),
                },
            },
            SettingChoice {
                value: "bypassPermissions",
                plain: Some(PlainWords {
                    words: "Allow everything",
                    meaning: "Asks nothing but what your own Claude rules say to ask or refuse",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudePermissionMode {
                    value: Some(ClaudePermissionMode::BypassPermissions),
                },
            },
            SettingChoice {
                value: "auto",
                plain: Some(PlainWords {
                    words: "Auto",
                    meaning: "Claude's classifier lets routine work run and blocks what it judges risky",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderClaudePermissionMode {
                    value: Some(ClaudePermissionMode::Auto),
                },
            },
        ]),
        reset: SettingMutation::ProviderClaudePermissionMode { value: None },
    },
    SettingDescriptor {
        key: BROKER_ENABLED,
        label: "Broker",
        description: "Whether every provider session is offered the broker's tools",
        group: SettingGroup::Orchestration,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerEnabled { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerEnabled { value: Some(false) },
            },
        ]),
        reset: SettingMutation::BrokerEnabled { value: None },
    },
    SettingDescriptor {
        key: BROKER_CROSS_WORKSPACE_SUBAGENTS,
        label: "Cross-workspace subagents",
        description: "Whether non-sidekick agents may spawn brokered subagents in other workspaces and on paired remotes",
        group: SettingGroup::Orchestration,
        scope: SettingScope::Server,
        // Turned on, it widens where every other Agent may spawn Subagents,
        // which no Sidekick may do for them (ADR 0043).
        sidekick: SidekickAccess::ReadOnly {
            why: "it widens which workspaces and paired remotes ordinary agents may spawn \
                  subagents in, which is the user's alone to allow",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerCrossWorkspaceSubagents {
                    value: Some(true),
                },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerCrossWorkspaceSubagents {
                    value: Some(false),
                },
            },
        ]),
        reset: SettingMutation::BrokerCrossWorkspaceSubagents { value: None },
    },
    SettingDescriptor {
        key: BROKER_FORGE_WRITES,
        label: "Pull request and issue changes",
        description: "What agents may change on GitHub through the broker: pull requests, their checks, and issues",
        group: SettingGroup::Orchestration,
        scope: SettingScope::Server,
        // It bounds what every other Agent may do to the user's repositories
        // in the user's name.
        sidekick: SidekickAccess::ReadOnly {
            why: "it bounds what agents may do on GitHub in the user's name, which is the user's \
                  alone to allow",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "full",
                plain: Some(PlainWords {
                    words: "Everything",
                    meaning: "Agents may also merge and approve pull requests",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerForgeWrites {
                    value: Some(BrokerForgeWrites::Full),
                },
            },
            SettingChoice {
                value: "noMergeOrApprove",
                plain: Some(PlainWords {
                    words: "No merging or approving",
                    meaning: "Agents may open, update and comment, but never merge or approve",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerForgeWrites {
                    value: Some(BrokerForgeWrites::NoMergeOrApprove),
                },
            },
            SettingChoice {
                value: "readOnly",
                plain: Some(PlainWords {
                    words: "Read only",
                    meaning: "Agents may read, link and watch, and change nothing",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerForgeWrites {
                    value: Some(BrokerForgeWrites::ReadOnly),
                },
            },
        ]),
        reset: SettingMutation::BrokerForgeWrites { value: None },
    },
    SettingDescriptor {
        key: BROKER_SUBAGENT_INACTIVITY_TIMEOUT,
        label: "Subagent inactivity notices",
        description: "How often to tell the delegating agent that a brokered subagent has gone quiet",
        group: SettingGroup::Orchestration,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "only the user can disable subagent supervision",
        },
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "off",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::BrokerSubagentInactivityTimeout {
                    value: Some(SubagentInactivityTimeout::Off),
                },
            }],
            accepts: "a positive whole number of seconds",
            spell: |settings| {
                settings
                    .broker
                    .subagent_inactivity_timeout
                    .seconds()
                    .map_or_else(
                        || "off".to_owned(),
                        |seconds| INACTIVITY_SECONDS.spell(seconds),
                    )
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(INACTIVITY_SECONDS)),
        },
        reset: SettingMutation::BrokerSubagentInactivityTimeout { value: None },
    },
    SettingDescriptor {
        key: BROKER_MAX_DEPTH,
        label: "Broker depth limit",
        description: "How many sessions deep the broker may spawn subagents, the top-level session counting as one",
        group: SettingGroup::Orchestration,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: BROKER_CAP_ACCEPTS,
            spell: |settings| BROKER_MAX_DEPTH_NUMERIC.spell(u64::from(settings.broker.max_depth)),
            chosen_at: Some(SettingChoiceSurface::Numeric(BROKER_MAX_DEPTH_NUMERIC)),
        },
        reset: SettingMutation::BrokerMaxDepth { value: None },
    },
    SettingDescriptor {
        key: BROKER_MAX_CONCURRENT_SUBAGENTS,
        label: "Broker concurrency limit",
        description: "How many brokered subagents may work at once beneath one top-level session",
        group: SettingGroup::Orchestration,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: BROKER_CAP_ACCEPTS,
            spell: |settings| {
                BROKER_MAX_CONCURRENT_SUBAGENTS_NUMERIC
                    .spell(u64::from(settings.broker.max_concurrent_subagents))
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(
                BROKER_MAX_CONCURRENT_SUBAGENTS_NUMERIC,
            )),
        },
        reset: SettingMutation::BrokerMaxConcurrentSubagents { value: None },
    },
    SettingDescriptor {
        key: SERVING_ENABLED,
        label: "Serving",
        description: "Whether this server accepts paired servers at all, on its listener or through the relays it serves through",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingEnabled { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingEnabled { value: Some(true) },
            },
        ]),
        reset: SettingMutation::ServingEnabled { value: None },
    },
    SettingDescriptor {
        key: SERVING_LISTENER,
        label: "Serving listener",
        description: "Whether, while serving, this server listens for paired servers at the serving bind address and port, beside the relays it serves through",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingListener { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingListener { value: Some(false) },
            },
        ]),
        reset: SettingMutation::ServingListener { value: None },
    },
    SettingDescriptor {
        key: SERVING_PORT,
        label: "Serving port",
        description: "The TCP port the serving listener binds",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Open {
            named: &[],
            accepts: "a port from 0 to 65535",
            spell: |settings| settings.serving.port.to_string(),
            chosen_at: Some(SettingChoiceSurface::Numeric(SERVING_PORT_NUMERIC)),
        },
        reset: SettingMutation::ServingPort { value: None },
    },
    SettingDescriptor {
        key: SERVING_UDP_PORT,
        label: "Serving UDP port",
        description: "Optional fixed local UDP port for direct HTTP/3; automatic selection tries the TCP port then an OS-assigned port",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Open {
            named: &[SettingChoice {
                value: "auto",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingUdpPort {
                    value: Some(ServingUdpPort::Auto),
                },
            }],
            accepts: "a port from 1 to 65535",
            spell: |settings| match settings.serving.udp_port {
                ServingUdpPort::Auto => "auto".to_owned(),
                ServingUdpPort::Fixed(port) => port.to_string(),
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(SERVING_UDP_PORT_NUMERIC)),
        },
        reset: SettingMutation::ServingUdpPort { value: None },
    },
    SettingDescriptor {
        key: SERVING_BIND_ADDRESS,
        label: "Serving bind address",
        description: "Which local network address the serving listener binds",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Open {
            named: &[
                SettingChoice {
                    value: "127.0.0.1",
                    plain: None,
                    needs_remote: false,
                    build_mutation: || SettingMutation::ServingBindAddress {
                        value: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                    },
                },
                SettingChoice {
                    value: "::1",
                    plain: None,
                    needs_remote: false,
                    build_mutation: || SettingMutation::ServingBindAddress {
                        value: Some(IpAddr::V6(Ipv6Addr::LOCALHOST)),
                    },
                },
                SettingChoice {
                    value: "0.0.0.0",
                    plain: None,
                    needs_remote: false,
                    build_mutation: || SettingMutation::ServingBindAddress {
                        value: Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                    },
                },
                SettingChoice {
                    value: "::",
                    plain: None,
                    needs_remote: false,
                    build_mutation: || SettingMutation::ServingBindAddress {
                        value: Some(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
                    },
                },
            ],
            accepts: "an IP address",
            spell: |settings| settings.serving.bind_address.to_string(),
            chosen_at: None,
        },
        reset: SettingMutation::ServingBindAddress { value: None },
    },
    SettingDescriptor {
        key: SERVING_RELAYS,
        label: "Relays",
        description: "The relays this server holds an entry for, each logged in to and served through only by its user's own choice on this machine; taken out of here, an entry stays until its user removes it",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Open {
            named: &[],
            accepts: "a list of https:// addresses each naming a relay's host, or http:// ones on \
                      this machine's loopback",
            spell: |settings| match settings.serving.relays.as_slice() {
                [] => "none".to_owned(),
                relays => relays.join(", "),
            },
            chosen_at: Some(SettingChoiceSurface::TextList(SERVING_RELAYS_LIST)),
        },
        reset: SettingMutation::ServingRelays { value: None },
    },
    SettingDescriptor {
        key: SERVING_HOSTNAMES,
        label: "Serving hostnames",
        description: "Share hostnames with all paired devices while the listener is open. Bare names follow local ports. For forwarding use host:443 for TCP only or host:443 (udp 8443) for both.",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Open {
            named: &[],
            accepts: "up to 16 hostnames as HOST, HOST:PORT or HOST:PORT (udp PORT)",
            spell: |settings| match settings.serving.hostnames.as_slice() {
                [] => "none".to_owned(),
                hostnames => hostnames.join(", "),
            },
            chosen_at: Some(SettingChoiceSurface::TextList(SERVING_HOSTNAMES_LIST)),
        },
        reset: SettingMutation::ServingHostnames { value: None },
    },
    SettingDescriptor {
        key: SERVING_DISCOVERY,
        label: "LAN discovery",
        description: "Whether to advertise this server for paired peers on the local network while the serving listener is open; turning this off stops advertising without disabling direct connections",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::Hidden,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingDiscovery { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ServingDiscovery { value: Some(false) },
            },
        ]),
        reset: SettingMutation::ServingDiscovery { value: None },
    },
    SettingDescriptor {
        key: NETWORK_MAP_TAILSCALE,
        label: "Tailscale address matching",
        description: "Whether to read local Tailscale status under existing permissions to identify when a live socket matches a Tailscale peer in the network map; turning this off stops reads and clears derived labels",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::DESKTOP,
        sidekick: SidekickAccess::ReadOnly {
            why: "reading local Tailscale status is a privacy choice that only the user changes",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::NetworkMapTailscale { value: Some(true) },
            },
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::NetworkMapTailscale { value: Some(false) },
            },
        ]),
        reset: SettingMutation::NetworkMapTailscale { value: None },
    },
    SettingDescriptor {
        key: FORGE_HOSTS,
        label: "Forge hosts",
        description: "The GitHub hosts this server reaches, each by its name: whether it is on, the account gh is asked for, and the SSH aliases a remote names it by. Tokens are never kept here",
        group: SettingGroup::Integrations,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "which hosts an agent's credentials reach is the user's to choose",
        },
        values: SettingValues::Open {
            named: &[],
            accepts: "an object naming each host, with its enabled, preferredUser and sshAliases",
            spell: spell_forge_hosts,
            chosen_at: None,
        },
        reset: SettingMutation::ForgeHosts { value: None },
    },
    SettingDescriptor {
        key: SERVER_DESCRIPTION,
        label: "Server description",
        description: "A short one-line description of this machine shared with paired peers when this server answers",
        group: SettingGroup::RemoteAccess,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadAndChange,
        values: SettingValues::Open {
            named: &[],
            accepts: "a short one-line description",
            spell: |settings| {
                if settings.server.description.is_empty() {
                    "none".to_owned()
                } else {
                    settings.server.description.clone()
                }
            },
            chosen_at: Some(SettingChoiceSurface::Text(SERVER_DESCRIPTION_TEXT)),
        },
        reset: SettingMutation::ServerDescription { value: None },
    },
    // The experimental Settings stand last, as the tab presenting them does.
    SettingDescriptor {
        key: PROVIDER_COPILOT_FUSION_TIERS,
        label: "Copilot Fusion tiers",
        description: "Whether Copilot's Auto model offers Fusion's routing tiers. Turned off, a session on a routing tier runs on plain Auto from its next turn",
        group: SettingGroup::Experimental,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "a routing tier is the user's alone to choose, and turning this off takes \
                  sessions off the one they chose",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotFusionTiers {
                    value: Some(false),
                },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::ProviderCopilotFusionTiers {
                    value: Some(true),
                },
            },
        ]),
        reset: SettingMutation::ProviderCopilotFusionTiers { value: None },
    },
    SettingDescriptor {
        key: COMPACTION_SCHEDULED_ENABLED,
        label: "Scheduled compaction",
        description: "Whether Shaman compacts an idle session of its own accord two minutes before its prompt cache lapses, so it goes cold small, where the lapse penalty reaches the Scheduled compaction minimum",
        group: SettingGroup::Experimental,
        scope: SettingScope::Server,
        sidekick: SCHEDULED_COMPACTION_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::CompactionScheduledEnabled {
                    value: Some(false),
                },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::CompactionScheduledEnabled {
                    value: Some(true),
                },
            },
        ]),
        reset: SettingMutation::CompactionScheduledEnabled { value: None },
    },
    SettingDescriptor {
        key: COMPACTION_SCHEDULED_MINIMUM_PENALTY,
        label: "Scheduled compaction minimum",
        description: "The least lapse penalty, in dollars, worth a scheduled compaction: a session forecast below it, or not forecast at all, goes cold as it is, and 0 compacts every session with any priced context",
        group: SettingGroup::Experimental,
        scope: SettingScope::Server,
        sidekick: SCHEDULED_COMPACTION_ACCESS,
        values: SettingValues::Open {
            named: &[],
            accepts: PenaltyThreshold::ACCEPTS,
            spell: |settings| {
                COMPACTION_SCHEDULED_MINIMUM_PENALTY_NUMERIC
                    .spell(settings.compaction.scheduled.minimum_penalty.cents())
            },
            chosen_at: Some(SettingChoiceSurface::Numeric(
                COMPACTION_SCHEDULED_MINIMUM_PENALTY_NUMERIC,
            )),
        },
        reset: SettingMutation::CompactionScheduledMinimumPenalty { value: None },
    },
    SettingDescriptor {
        key: COMPACTION_SCHEDULED_SESSIONS,
        label: "Scheduled compaction reaches",
        description: "Whether a scheduled compaction reaches only sessions that are not settled, or settled ones too",
        group: SettingGroup::Experimental,
        scope: SettingScope::Server,
        sidekick: SCHEDULED_COMPACTION_ACCESS,
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "active",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::CompactionScheduledSessions {
                    value: Some(ScheduledCompactionSessions::Active),
                },
            },
            SettingChoice {
                value: "all",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::CompactionScheduledSessions {
                    value: Some(ScheduledCompactionSessions::All),
                },
            },
        ]),
        reset: SettingMutation::CompactionScheduledSessions { value: None },
    },
    SettingDescriptor {
        key: INTERACTIVE_PAIRING,
        label: "Interactive pairing",
        description: "Whether this server may participate in experimental interactive pairing over a shared relay; off by default while the protocol awaits independent cryptographic review",
        group: SettingGroup::Experimental,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "interactive pairing is experimental and awaits independent cryptographic review, so only the user may turn it on or off",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "false",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::InteractivePairing { value: Some(false) },
            },
            SettingChoice {
                value: "true",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::InteractivePairing { value: Some(true) },
            },
        ]),
        reset: SettingMutation::InteractivePairing { value: None },
    },
    SettingDescriptor {
        key: UPDATES_MODE,
        label: "Software updates",
        description: "Whether Shaman downloads and stages updates in the background, only checks for them, or does neither until asked",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "whether Shaman keeps itself up to date is the user's alone to choose, and an \
                  agent turning it off would leave Shaman without fixes unseen",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "auto",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::UpdatesMode {
                    value: Some(UpdateMode::Auto),
                },
            },
            SettingChoice {
                value: "check_only",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::UpdatesMode {
                    value: Some(UpdateMode::CheckOnly),
                },
            },
            SettingChoice {
                value: "off",
                plain: None,
                needs_remote: false,
                build_mutation: || SettingMutation::UpdatesMode {
                    value: Some(UpdateMode::Off),
                },
            },
        ]),
        reset: SettingMutation::UpdatesMode { value: None },
    },
    SettingDescriptor {
        key: VISUALS_PREVIEW_BROWSER,
        label: "Preview browser",
        description: "How this server prepares the headless browser for HTML visual previews",
        group: SettingGroup::General,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "whether this server downloads the preview browser or allows HTML visual \
                  authoring is the user's alone to choose",
        },
        values: SettingValues::Fixed(&[
            SettingChoice {
                value: "automatic",
                plain: Some(PlainWords {
                    words: "Automatic",
                    meaning: "Download and verify the preview browser on first preview, unless on \
                              a low-data or metered connection",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::VisualsPreviewBrowser {
                    value: Some(PreviewBrowserMode::Automatic),
                },
            },
            SettingChoice {
                value: "manual",
                plain: Some(PlainWords {
                    words: "Manual",
                    meaning: "Use an installed preview browser and point to explicit setup when \
                              missing",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::VisualsPreviewBrowser {
                    value: Some(PreviewBrowserMode::Manual),
                },
            },
            SettingChoice {
                value: "disabled",
                plain: Some(PlainWords {
                    words: "Disabled",
                    meaning: "Withhold HTML visual authoring tools while keeping Mermaid diagrams \
                              and existing visuals usable",
                }),
                needs_remote: false,
                build_mutation: || SettingMutation::VisualsPreviewBrowser {
                    value: Some(PreviewBrowserMode::Disabled),
                },
            },
        ]),
        reset: SettingMutation::VisualsPreviewBrowser { value: None },
    },
];

/// The Setting through which the user turns one Provider on or off, which is
/// what a surface presenting the Provider itself edits. Looked up by the key
/// the schema keys Enablement on, so a Provider and its Enablement are tied by
/// the Provider's own identity rather than by a second table to keep in step.
pub fn provider_enablement(provider: &ProviderId) -> Option<&'static SettingDescriptor> {
    let key = format!("provider.{provider}.enabled");
    SCHEMA.iter().find(|descriptor| descriptor.key == key)
}

/// Everything else one Provider is configured by, in schema order: the
/// Settings a surface presenting the Provider lists as the Provider's own, its
/// Enablement left out because the Provider itself is that Setting's surface. Keyed on the
/// Provider's own identity like [`provider_enablement`], so a Setting joins the
/// Provider it names by being written down once. An Experimental Setting
/// configuring the Provider is not among them: the tab of its group presents it,
/// so a reader meets it knowing it is still finding its shape.
pub fn provider_settings(provider: &ProviderId) -> Vec<&'static SettingDescriptor> {
    let prefix = format!("provider.{provider}.");
    // Read off `provider_enablement` rather than spelled again here, so the
    // key the Provider's own row stands for is written down once.
    let enablement = provider_enablement(provider).map(|descriptor| descriptor.key);
    SCHEMA
        .iter()
        .filter(|descriptor| {
            descriptor.group == SettingGroup::Providers
                && descriptor.key.starts_with(&prefix)
                && Some(descriptor.key) != enablement
        })
        .collect()
}

/// One of the Settings each ACP Provider takes under `provider.<id>`
/// (ADR-0091). Unlike a Setting of [`SCHEMA`], it is one for every ID an ACP
/// Provider may take, and what it holds is the pin alone: whether an ACP
/// Provider is enabled where nothing pins it is its source's to say, so no
/// built-in default stands in for one.
///
/// So these Settings are declared in halves of their own beside the
/// schema's two. A [`SettingDescriptor`] names one key and resets through a
/// mutation naming no Provider, which no key with an ID in it can be;
/// [`ACP_PROVIDER_SCHEMA`] is what every Client reads of each of these, as
/// [`SCHEMA`] is of the rest, and the Server's `acp_providers::declaration`
/// is what only the Server needs of each, as `server_declaration` is. The
/// compiler holds both to every variant here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcpProviderSetting {
    /// Whether the Provider is on.
    Enabled,
    /// The name it is shown by.
    DisplayName,
    /// Its Approval Posture.
    Permissions,
    /// How it is started, for one the user defines by hand.
    Launch,
}

/// What a Client reads of an [`AcpProviderSetting`], as a
/// [`SettingDescriptor`] says it of a Setting of [`SCHEMA`]. The Server
/// declares what else it needs of each beside it, by the Setting.
pub struct AcpProviderSettingDescriptor {
    pub setting: AcpProviderSetting,
    /// What a Config Document calls it beneath `provider.<id>`.
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    /// Which tab of the settings panel presents it: every one of them is
    /// a Provider's.
    pub group: SettingGroup,
    pub scope: SettingScope,
    /// What a Sidekick may do with this Setting through its Tools.
    pub sidekick: SidekickAccess,
}

/// Every Setting an ACP Provider takes, in the order a surface lists them:
/// the Client's half of their declaration, as [`SCHEMA`] is of the schema's
/// Settings, and needed because a Setting keyed by an ID can have no one key
/// for a [`SettingDescriptor`] to name (ADR-0091). The Server's half is
/// `acp_providers::declaration`, beside `server_declaration`.
pub const ACP_PROVIDER_SCHEMA: &[AcpProviderSettingDescriptor] = &[
    AcpProviderSettingDescriptor {
        setting: AcpProviderSetting::Enabled,
        name: ACP_PROVIDER_ENABLED,
        label: "Enabled",
        description: "Whether Shaman starts this provider and offers its models; on for one you \
                      installed or defined, off for one Shaman only found",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "it decides whether Shaman starts a provider's program, which is the \
                  user's to choose",
        },
    },
    AcpProviderSettingDescriptor {
        setting: AcpProviderSetting::DisplayName,
        name: ACP_PROVIDER_DISPLAY_NAME,
        label: "Display name",
        description: "The name this provider is shown by, over the one it comes with",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "it is the name the user knows a provider by, which no agent may give \
                  another",
        },
    },
    AcpProviderSettingDescriptor {
        setting: AcpProviderSetting::Permissions,
        name: ACP_PROVIDER_PERMISSIONS,
        label: "Permissions",
        description: "What Shaman answers when this provider asks permission for a tool use",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: APPROVAL_POSTURE_ACCESS,
    },
    AcpProviderSettingDescriptor {
        setting: AcpProviderSetting::Launch,
        name: ACP_PROVIDER_LAUNCH,
        label: "Command",
        description: "How Shaman starts a provider you define by hand: a command, its arguments, \
                      and variables laid over the server's environment",
        group: SettingGroup::Providers,
        scope: SettingScope::Server,
        sidekick: SidekickAccess::ReadOnly {
            why: "it names a program Shaman runs as the user",
        },
    },
];

impl AcpProviderSetting {
    /// Every one, in the order a surface lists them.
    pub const ALL: [Self; 4] = [
        Self::Enabled,
        Self::DisplayName,
        Self::Permissions,
        Self::Launch,
    ];

    /// What a Client reads of this Setting.
    pub fn descriptor(self) -> &'static AcpProviderSettingDescriptor {
        ACP_PROVIDER_SCHEMA
            .iter()
            .find(|descriptor| descriptor.setting == self)
            .expect("every ACP provider setting is declared")
    }

    /// What a Config Document calls it beneath `provider.<id>`.
    pub fn name(self) -> &'static str {
        self.descriptor().name
    }

    /// The Setting a Config Document calls `name` beneath `provider.<id>`.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|setting| setting.name() == name)
    }

    /// Its dotted key for the ACP Provider `provider`.
    pub fn key(self, provider: &ProviderId) -> String {
        format!("{PROVIDER}.{provider}.{}", self.name())
    }

    /// The Setting `key` names and the ACP Provider it is of, where it is
    /// one: `provider.<id>.<name>`, with an ID an ACP Provider may take.
    pub fn of_key(key: &str) -> Option<(Self, ProviderId)> {
        let rest = key.strip_prefix(PROVIDER)?.strip_prefix('.')?;
        let (id, name) = rest.split_once('.')?;
        if ProviderId::acp_refusal(id).is_some() {
            return None;
        }
        Some((Self::named(name)?, ProviderId::new(id)))
    }

    /// The pin taking this Setting's pin out.
    pub fn unpinned(self) -> AcpProviderPin {
        match self {
            Self::Enabled => AcpProviderPin::Enabled(None),
            Self::DisplayName => AcpProviderPin::DisplayName(None),
            Self::Permissions => AcpProviderPin::Permissions(None),
            Self::Launch => AcpProviderPin::Launch(None),
        }
    }

    /// The pin holding this Setting where `pinned` has it, which is no pin
    /// where it holds none.
    pub fn pinned_in(self, pinned: Option<&AcpProviderSettings>) -> AcpProviderPin {
        match self {
            Self::Enabled => AcpProviderPin::Enabled(pinned.and_then(|pinned| pinned.enabled)),
            Self::DisplayName => {
                AcpProviderPin::DisplayName(pinned.and_then(|pinned| pinned.display_name.clone()))
            }
            Self::Permissions => {
                AcpProviderPin::Permissions(pinned.and_then(|pinned| pinned.permissions))
            }
            Self::Launch => AcpProviderPin::Launch(pinned.and_then(|pinned| pinned.launch.clone())),
        }
    }

    /// The change that takes its pin out for `provider`.
    pub fn reset(self, provider: &ProviderId) -> SettingMutation {
        SettingMutation::ProviderAcp {
            provider: provider.clone(),
            pin: self.unpinned(),
        }
    }

    /// The change pinning it for `provider` exactly where `settings` have
    /// it, which is no pin where they hold none.
    pub fn in_force(self, provider: &ProviderId, settings: &EffectiveSettings) -> SettingMutation {
        SettingMutation::ProviderAcp {
            provider: provider.clone(),
            pin: self.pinned_in(settings.acp_provider(provider)),
        }
    }

    /// The Setting a change pins and the ACP Provider it is of, where the
    /// change is of one.
    pub fn of_mutation(mutation: &SettingMutation) -> Option<(Self, &ProviderId)> {
        match mutation {
            SettingMutation::ProviderAcp { provider, pin } => Some((pin.setting(), provider)),
            _ => None,
        }
    }
}

impl AcpProviderPin {
    /// The Setting this pins.
    pub fn setting(&self) -> AcpProviderSetting {
        match self {
            Self::Enabled(_) => AcpProviderSetting::Enabled,
            Self::DisplayName(_) => AcpProviderSetting::DisplayName,
            Self::Permissions(_) => AcpProviderSetting::Permissions,
            Self::Launch(_) => AcpProviderSetting::Launch,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::discriminant;

    use super::*;
    use crate::{AcpPermissions, ApprovalPosture, ClientKind};

    /// An ACP Provider's Setting is named by its key alone, for any ID an
    /// ACP Provider may take, and never for a Native Provider's.
    #[test]
    fn an_acp_provider_setting_is_named_by_its_key_for_an_acp_provider_alone() {
        let gemini = ProviderId::new("gemini");
        for setting in AcpProviderSetting::ALL {
            let key = setting.key(&gemini);
            assert_eq!(
                AcpProviderSetting::of_key(&key),
                Some((setting, gemini.clone()))
            );
            assert_eq!(
                AcpProviderSetting::of_mutation(&setting.reset(&gemini)),
                Some((setting, &gemini))
            );
            assert_eq!(
                setting.in_force(&gemini, &EffectiveSettings::default()),
                setting.reset(&gemini),
                "nothing pinned is in force as no pin"
            );
        }
        assert_eq!(
            AcpProviderSetting::of_key("provider.gemini.permissions"),
            Some((AcpProviderSetting::Permissions, gemini))
        );
        for key in [
            "provider.codex.permissions",
            "provider.claude.acp",
            "provider.My-Acp.enabled",
            "provider.gemini.permissionMode",
            "provider.gemini",
            "serving.gemini.enabled",
        ] {
            assert_eq!(AcpProviderSetting::of_key(key), None, "{key}");
        }
        for descriptor in ACP_PROVIDER_SCHEMA {
            assert_eq!(descriptor.group, SettingGroup::Providers);
            assert_eq!(descriptor.scope, SettingScope::Server);
        }
    }

    /// A change of an ACP Provider's Setting names the Provider and the pin,
    /// each as a Config Document spells it, and reads back as it was sent.
    #[test]
    fn a_change_of_an_acp_providers_setting_names_its_provider_and_pin() {
        let change = SettingMutation::ProviderAcp {
            provider: ProviderId::new("gemini"),
            pin: AcpProviderPin::Permissions(Some(AcpPermissions::DontAsk)),
        };
        let spelled = serde_json::to_value(&change).expect("a change serializes");
        assert_eq!(
            spelled,
            serde_json::json!({
                "setting": "provider_acp",
                "provider": "gemini",
                "pin": { "name": "permissions", "value": "dontAsk" },
            })
        );
        assert_eq!(
            serde_json::from_value::<SettingMutation>(spelled).expect("it reads back"),
            change
        );
        for setting in AcpProviderSetting::ALL {
            let unpinned = serde_json::to_value(setting.unpinned()).expect("a pin serializes");
            assert_eq!(unpinned["name"], setting.name(), "{setting:?}");
            assert!(unpinned["value"].is_null(), "{setting:?}");
        }
    }

    /// An ACP Provider's Sessions take its `permissions` pin as their
    /// posture, `ask` where nothing pins it, and its enablement is its pin
    /// where there is one and its source's default where there is not.
    #[test]
    fn native_providers_default_to_disabled() {
        let settings = EffectiveSettings::default();
        for id in crate::NATIVE_PROVIDER_IDS {
            let provider = ProviderId::new(id);
            assert!(
                !settings.provider_enabled(&provider, crate::ProviderSource::Native),
                "{id} must default to disabled"
            );
        }
        assert!(!settings.provider.codex.enabled);
        assert!(!settings.provider.copilot.enabled);
        assert!(!settings.provider.claude.enabled);
    }

    #[test]
    fn an_acp_provider_reads_its_posture_and_enablement_from_its_pins() {
        let gemini = ProviderId::new("gemini");
        let mut settings = EffectiveSettings::default();
        assert_eq!(
            ApprovalPosture::for_provider(&gemini, Some(crate::ProviderKind::Acp), &settings),
            Some(ApprovalPosture::Acp {
                provider_id: gemini.clone(),
                permissions: AcpPermissions::Ask,
            })
        );
        assert!(settings.provider_enabled(&gemini, crate::ProviderSource::Manual));
        assert!(settings.provider_enabled(&gemini, crate::ProviderSource::Registry));
        assert!(!settings.provider_enabled(&gemini, crate::ProviderSource::AutoDetected));

        settings.provider.acp.insert(
            gemini.clone(),
            crate::AcpProviderSettings {
                enabled: Some(true),
                permissions: Some(AcpPermissions::DontAsk),
                ..Default::default()
            },
        );
        assert_eq!(
            ApprovalPosture::for_provider(&gemini, Some(crate::ProviderKind::Acp), &settings),
            Some(ApprovalPosture::Acp {
                provider_id: gemini.clone(),
                permissions: AcpPermissions::DontAsk,
            })
        );
        assert!(settings.provider_enabled(&gemini, crate::ProviderSource::AutoDetected));
        settings.provider.acp.get_mut(&gemini).unwrap().enabled = Some(false);
        assert!(!settings.provider_enabled(&gemini, crate::ProviderSource::Manual));
        assert_eq!(
            ApprovalPosture::for_provider(
                &ProviderId::new("Not An Id"),
                Some(crate::ProviderKind::Acp),
                &settings
            ),
            None,
            "no ACP Provider takes an ID like that"
        );
    }

    /// A Provider's posture follows the kind it is, where a side knows it,
    /// rather than the shape of its ID: a Provider hosted as Native under an
    /// ID an ACP Provider could take has no posture Shaman can name, and an
    /// ACP Provider is never handed a Native ID's. Only where the kind is
    /// not known is it read from the ID.
    #[test]
    fn a_providers_posture_follows_its_kind_and_its_id_only_where_the_kind_is_unknown() {
        use crate::ProviderKind::{Acp, Native, Unknown};
        let settings = EffectiveSettings::default();
        let posture =
            |id: &str, kind| ApprovalPosture::for_provider(&ProviderId::new(id), kind, &settings);
        assert_eq!(posture("controlled", Some(Native)), None);
        assert_eq!(posture("controlled", Some(Unknown)), None);
        assert_eq!(posture("claude", Some(Acp)), None);
        assert_eq!(
            posture("controlled", None),
            posture("controlled", Some(Acp))
        );
        assert!(matches!(
            posture("controlled", Some(Acp)),
            Some(ApprovalPosture::Acp { .. })
        ));
        for native in crate::NATIVE_PROVIDER_IDS {
            assert_eq!(posture(native, None), posture(native, Some(Native)));
            assert!(posture(native, None).is_some(), "{native}");
        }
    }

    #[test]
    fn broker_remote_access_and_experimental_settings_have_separate_groups() {
        assert_eq!(
            SettingGroup::ALL.map(SettingGroup::name),
            [
                "appearance",
                "general",
                "transcript",
                "providers",
                "integrations",
                "source_control",
                "orchestration",
                "remote_access",
                "experimental",
            ]
        );
        assert_eq!(
            SettingGroup::named("orchestration"),
            Some(SettingGroup::Orchestration)
        );
        let grouped = |group: SettingGroup| {
            SCHEMA
                .iter()
                .filter(|descriptor| descriptor.group == group)
                .map(|descriptor| descriptor.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            grouped(SettingGroup::Orchestration),
            [
                keys::BROKER_ENABLED,
                keys::BROKER_CROSS_WORKSPACE_SUBAGENTS,
                keys::BROKER_FORGE_WRITES,
                keys::BROKER_SUBAGENT_INACTIVITY_TIMEOUT,
                keys::BROKER_MAX_DEPTH,
                keys::BROKER_MAX_CONCURRENT_SUBAGENTS,
            ]
        );
        assert_eq!(
            grouped(SettingGroup::RemoteAccess),
            [
                keys::SERVING_ENABLED,
                keys::SERVING_LISTENER,
                keys::SERVING_PORT,
                keys::SERVING_UDP_PORT,
                keys::SERVING_BIND_ADDRESS,
                keys::SERVING_RELAYS,
                keys::SERVING_HOSTNAMES,
                keys::SERVING_DISCOVERY,
                keys::NETWORK_MAP_TAILSCALE,
                keys::SERVER_DESCRIPTION,
            ]
        );
        assert_eq!(
            grouped(SettingGroup::Experimental),
            [
                keys::PROVIDER_COPILOT_FUSION_TIERS,
                keys::COMPACTION_SCHEDULED_ENABLED,
                keys::COMPACTION_SCHEDULED_MINIMUM_PENALTY,
                keys::COMPACTION_SCHEDULED_SESSIONS,
                keys::INTERACTIVE_PAIRING,
            ]
        );
    }

    /// The writing style stands first among what it governs, its own
    /// instructions directly beneath it, which are shown and kept whichever
    /// style is in force and said quietly to have no effect under another.
    #[test]
    fn the_writing_instructions_stand_beneath_the_style_that_follows_them() {
        let style = setting(keys::SOURCE_CONTROL_WRITING_STYLE);
        let instructions = setting(keys::SOURCE_CONTROL_WRITING_STYLE_INSTRUCTIONS);
        let grouped = SCHEMA
            .iter()
            .filter(|descriptor| descriptor.group == SettingGroup::SourceControl)
            .map(|descriptor| descriptor.key)
            .collect::<Vec<_>>();
        let at = grouped.iter().position(|key| *key == style.key).unwrap();
        assert_eq!(grouped[at + 1], instructions.key);
        for descriptor in [style, instructions] {
            assert_eq!(descriptor.scope, SettingScope::Server);
            assert!(matches!(
                descriptor.sidekick,
                SidekickAccess::ReadOnly { .. }
            ));
        }
        assert_eq!(
            style.default_spelling().as_deref(),
            Some("repositoryConventions")
        );
        let Some(SettingChoiceSurface::Text(text)) = instructions.chosen_at() else {
            panic!("the instructions are written in a text editor");
        };
        let mut settings = EffectiveSettings::default();
        settings.source_control.writing_style_instructions = "Be brief.\nNo emoji.".into();
        assert_eq!(text.seed(&settings), "Be brief.\nNo emoji.");
        assert_eq!(
            text.inactive(&settings),
            Some("Applies when writing style is Custom instructions")
        );
        assert_eq!(
            instructions.spelling(&settings).as_deref(),
            Some("Be brief. …")
        );
        settings.source_control.writing_style = WritingStyle::CustomInstructions;
        assert_eq!(text.inactive(&settings), None);
    }

    #[test]
    fn a_text_setting_is_held_to_its_length_in_characters_however_its_lines_end() {
        let text = WRITING_STYLE_INSTRUCTIONS_TEXT;
        assert_eq!(text.counter(""), "0 / 2,000");
        assert_eq!(text.counter("é\r\né"), "3 / 2,000");
        let longest = "é".repeat(2_000);
        assert_eq!(text.counter(&longest), "2,000 / 2,000");
        assert_eq!(
            text.accept(&longest),
            Ok(SettingMutation::SourceControlWritingStyleInstructions {
                value: Some(longest.clone()),
            })
        );
        assert_eq!(
            text.accept(&format!("{longest}é")),
            Err("it may run to 2,000 characters at most".to_owned())
        );
        assert_eq!(
            text.accept("one\r\ntwo\u{1b}[31m\tthree"),
            Ok(SettingMutation::SourceControlWritingStyleInstructions {
                value: Some("one\ntwo[31m\tthree".into()),
            })
        );
    }

    /// Whether non-Sidekick Agents may spawn Subagents in other Workspaces and
    /// on paired Remotes is a Server Setting, on until the user turns it off.
    #[test]
    fn cross_workspace_subagents_is_a_server_setting_on_by_default() {
        let descriptor = setting(keys::BROKER_CROSS_WORKSPACE_SUBAGENTS);
        assert_eq!(descriptor.label, "Cross-workspace subagents");
        assert_eq!(descriptor.scope, SettingScope::Server);
        assert_eq!(descriptor.group, SettingGroup::Orchestration);
        assert!(
            EffectiveSettings::default()
                .broker
                .cross_workspace_subagents
        );
        assert_eq!(descriptor.default_spelling().as_deref(), Some("true"));
        assert_eq!(
            descriptor
                .values
                .named()
                .iter()
                .map(|choice| choice.mutation())
                .collect::<Vec<_>>(),
            [
                SettingMutation::BrokerCrossWorkspaceSubagents { value: Some(true) },
                SettingMutation::BrokerCrossWorkspaceSubagents { value: Some(false) },
            ]
        );
    }

    #[test]
    fn visuals_preview_browser_is_a_server_setting_defaulting_to_automatic() {
        let descriptor = setting(keys::VISUALS_PREVIEW_BROWSER);
        assert_eq!(descriptor.label, "Preview browser");
        assert_eq!(descriptor.scope, SettingScope::Server);
        assert_eq!(descriptor.group, SettingGroup::General);
        assert!(matches!(
            descriptor.sidekick,
            SidekickAccess::ReadOnly { .. }
        ));
        assert_eq!(
            EffectiveSettings::default().visuals.preview_browser,
            PreviewBrowserMode::Automatic
        );
        let choices = descriptor.values.named();
        let values: Vec<&str> = choices.iter().map(|c| c.value).collect();
        assert_eq!(values, vec!["automatic", "manual", "disabled"]);
        let labels: Vec<&str> = choices
            .iter()
            .map(|c| c.plain.expect("plain label").words)
            .collect();
        assert_eq!(labels, vec!["Automatic", "Manual", "Disabled"]);
    }

    #[test]
    fn visuals_display_is_a_desktop_transcript_setting_defaulting_to_interactive() {
        let descriptor = setting(keys::VISUALS_DISPLAY);
        assert_eq!(descriptor.label, "Visual display");
        assert_eq!(descriptor.scope, SettingScope::DESKTOP);
        assert_eq!(descriptor.group, SettingGroup::Transcript);
        assert!(matches!(
            descriptor.sidekick,
            SidekickAccess::ReadOnly { .. }
        ));
        assert_eq!(
            EffectiveSettings::default().visuals.display,
            VisualDisplayMode::Interactive
        );
        let choices = descriptor.values.named();
        let values: Vec<&str> = choices.iter().map(|c| c.value).collect();
        assert_eq!(values, vec!["interactive", "on_demand", "static"]);
        let labels: Vec<&str> = choices
            .iter()
            .map(|c| c.plain.expect("plain label").words)
            .collect();
        assert_eq!(labels, vec!["Interactive", "On demand", "Static"]);
    }

    /// What Agents may change on a Forge is a Server Setting the user alone
    /// changes, everything until they say otherwise.
    #[test]
    fn forge_writes_is_a_server_setting_of_three_values_a_sidekick_only_reads() {
        let descriptor = setting(keys::BROKER_FORGE_WRITES);
        assert_eq!(descriptor.scope, SettingScope::Server);
        assert_eq!(descriptor.group, SettingGroup::Orchestration);
        assert!(matches!(
            descriptor.sidekick,
            SidekickAccess::ReadOnly { .. }
        ));
        assert_eq!(descriptor.default_spelling().as_deref(), Some("full"));
        let spelled = descriptor
            .values
            .named()
            .iter()
            .map(|choice| choice.value)
            .collect::<Vec<_>>();
        assert_eq!(spelled, ["full", "noMergeOrApprove", "readOnly"]);
    }

    /// The shared Broker caps every Session's tree is held to: four Sessions
    /// deep, the top-level one counting as the first, and ten brokered
    /// Subagents working at once beneath it.
    #[test]
    fn the_broker_caps_default_to_four_deep_and_ten_at_once() {
        let defaults = EffectiveSettings::default();
        assert_eq!(defaults.broker.max_depth, 4);
        assert_eq!(defaults.broker.max_concurrent_subagents, 10);
        assert_eq!(
            setting(keys::BROKER_MAX_DEPTH)
                .default_spelling()
                .as_deref(),
            Some("4")
        );
        assert_eq!(
            setting(keys::BROKER_MAX_CONCURRENT_SUBAGENTS)
                .default_spelling()
                .as_deref(),
            Some("10")
        );
    }

    /// The Server declares what it adds to a Setting by the mutation that
    /// resets it, so no two Settings may share one.
    #[test]
    fn every_setting_resets_through_a_mutation_of_its_own() {
        for (index, setting) in SCHEMA.iter().enumerate() {
            for other in &SCHEMA[index + 1..] {
                assert_ne!(
                    discriminant(&setting.reset),
                    discriminant(&other.reset),
                    "{} and {} reset through one mutation",
                    setting.key,
                    other.key
                );
            }
        }
    }

    /// A Client tells a Setting's built-in default from the table alone: it
    /// can name or spell it, and a Fixed Setting's is one of its own values,
    /// which a surface marks among them.
    #[test]
    fn every_setting_names_its_built_in_default_from_the_descriptor_alone() {
        for setting in SCHEMA {
            assert_eq!(
                discriminant(&setting.built_in_default()),
                discriminant(&setting.reset),
                "{}'s default is a pin of itself",
                setting.key
            );
            let spelling = setting
                .default_spelling()
                .unwrap_or_else(|| panic!("{} cannot say its default", setting.key));
            match (&setting.values, setting.default_choice()) {
                (SettingValues::Fixed(_), None) => {
                    panic!("{}'s default is none of its values", setting.key)
                }
                (_, Some(choice)) => assert_eq!(choice.value, spelling, "{}", setting.key),
                (SettingValues::Open { .. }, None) => {}
            }
        }
    }

    /// A Setting's default is told apart from every other value it names.
    #[test]
    fn only_the_default_choice_pins_the_built_in_default() {
        for setting in SCHEMA {
            let default = setting.built_in_default();
            let defaults = setting
                .values
                .named()
                .iter()
                .filter(|choice| choice.mutation() == default)
                .map(|choice| choice.value)
                .collect::<Vec<_>>();
            assert_eq!(
                defaults,
                setting
                    .default_choice()
                    .map(|choice| choice.value)
                    .into_iter()
                    .collect::<Vec<_>>(),
                "{}",
                setting.key
            );
        }
    }

    /// A value in force other than the default is told apart from it, read in
    /// the words of its choice beside the default's.
    #[test]
    fn a_value_off_its_default_is_told_apart_from_it() {
        let events = setting(keys::NOTIFICATIONS_EVENTS);
        let mut settings = EffectiveSettings::default();
        settings.notifications.events = NotificationEvents::Attention;
        assert!(!events.holds_default(&settings));
        assert_eq!(events.spelling(&settings).as_deref(), Some("attention"));
        assert_eq!(events.default_spelling().as_deref(), Some("all"));
        settings.notifications.events = NotificationEvents::All;
        assert!(events.holds_default(&settings));
    }

    /// Each value a desktop Setting names sends the change that pins it, and
    /// its reset takes the pin out.
    #[test]
    fn a_desktop_setting_sends_the_change_each_value_names() {
        let density = setting(keys::SIDEBAR_ROW_DENSITY);
        assert_eq!(
            density
                .values
                .named()
                .iter()
                .map(|choice| (choice.value, choice.mutation()))
                .collect::<Vec<_>>(),
            [
                ("detailed", SidebarRowDensity::Detailed),
                ("balanced", SidebarRowDensity::Balanced),
                ("compact", SidebarRowDensity::Compact),
            ]
            .map(|(value, density)| (
                value,
                SettingMutation::SidebarRowDensity {
                    value: Some(density)
                }
            ))
        );
        assert_eq!(
            density.reset,
            SettingMutation::SidebarRowDensity { value: None }
        );
    }

    /// The Settings the desktop app brought, as each Client reads them: how
    /// tall a Sidebar row is drawn is the TUI's as well.
    #[test]
    fn the_desktop_settings_start_where_the_spec_has_them() {
        for (key, default, in_the_tui) in [
            (keys::SIDEBAR_ROW_DENSITY, "detailed", true),
            (keys::NOTIFICATIONS_EVENTS, "all", false),
        ] {
            let setting = setting(key);
            assert!(setting.scope.offered_to(ClientKind::Desktop), "{key}");
            assert_eq!(
                setting.scope.offered_to(ClientKind::Tui),
                in_the_tui,
                "{key}"
            );
            assert_eq!(
                setting.default_choice().map(|choice| choice.value),
                Some(default),
                "{key}"
            );
        }
    }

    /// Every posture value's plain words and meaning, as the spec's table has
    /// them and in its order: a reader reads these, so a word drifting is a
    /// change to what they are told, made here on purpose or not at all.
    const POSTURE_WORDS: [(&str, &str, PlainWords); 14] = [
        (
            keys::PROVIDER_CLAUDE_PERMISSION_MODE,
            "default",
            PlainWords {
                words: "Ask each time",
                meaning: "Asks before an edit, a command that changes anything, or a fetch from the network",
            },
        ),
        (
            keys::PROVIDER_CLAUDE_PERMISSION_MODE,
            "acceptEdits",
            PlainWords {
                words: "Accept edits",
                meaning: "Edits, moves and deletes files in the working directory unasked; asks before other commands",
            },
        ),
        (
            keys::PROVIDER_CLAUDE_PERMISSION_MODE,
            "dontAsk",
            PlainWords {
                words: "Never ask",
                meaning: "Asks nothing, and refuses what it would have asked about",
            },
        ),
        (
            keys::PROVIDER_CLAUDE_PERMISSION_MODE,
            "bypassPermissions",
            PlainWords {
                words: "Allow everything",
                meaning: "Asks nothing but what your own Claude rules say to ask or refuse",
            },
        ),
        (
            keys::PROVIDER_CLAUDE_PERMISSION_MODE,
            "auto",
            PlainWords {
                words: "Auto",
                meaning: "Claude's classifier lets routine work run and blocks what it judges risky",
            },
        ),
        (
            keys::PROVIDER_CODEX_APPROVAL_POLICY,
            "untrusted",
            PlainWords {
                words: "Ask each time",
                meaning: "Asks before every command and every edit, unless a Codex rule allows it",
            },
        ),
        (
            keys::PROVIDER_CODEX_APPROVAL_POLICY,
            "on-request",
            PlainWords {
                words: "Ask when needed",
                meaning: "Works inside the sandbox unasked, and asks when the agent wants out of it",
            },
        ),
        (
            keys::PROVIDER_CODEX_APPROVAL_POLICY,
            "never",
            PlainWords {
                words: "Never ask",
                meaning: "Asks nothing, and refuses what the sandbox stops",
            },
        ),
        (
            keys::PROVIDER_CODEX_SANDBOX_MODE,
            "read-only",
            PlainWords {
                words: "Read only",
                meaning: "Unasked work reads anywhere and writes nothing, with no network",
            },
        ),
        (
            keys::PROVIDER_CODEX_SANDBOX_MODE,
            "workspace-write",
            PlainWords {
                words: "Write in workspace",
                meaning: "Unasked work writes in the session's directory and temp directories, with no network",
            },
        ),
        (
            keys::PROVIDER_CODEX_SANDBOX_MODE,
            "danger-full-access",
            PlainWords {
                words: "Full access",
                meaning: "No sandbox: reads and writes anywhere, network included",
            },
        ),
        (
            keys::PROVIDER_COPILOT_PERMISSIONS,
            "ask",
            PlainWords {
                words: "Ask each time",
                meaning: "Asks before each kind of tool use, reads and fetches included",
            },
        ),
        (
            keys::PROVIDER_COPILOT_PERMISSIONS,
            "auto",
            PlainWords {
                words: "Auto",
                meaning: "Copilot's judge passes what it recommends and asks about the rest",
            },
        ),
        (
            keys::PROVIDER_COPILOT_PERMISSIONS,
            "allowAll",
            PlainWords {
                words: "Allow everything",
                meaning: "Asks nothing, unless your organisation requires a person's decision",
            },
        ),
    ];

    /// One Setting an Approval Posture is made of, and every value its type
    /// can hold as the pin of it.
    struct PostureSetting {
        key: &'static str,
        values: Vec<SettingMutation>,
    }

    /// Every Setting an Approval Posture is made of: each Provider the schema
    /// names that has a posture, and each Setting its kind of posture takes.
    /// The match names every kind of posture, and every part of one, so a
    /// Provider or a part a posture gains stops this building until its
    /// Settings are named here.
    fn posture_settings() -> Vec<PostureSetting> {
        let defaults = EffectiveSettings::default();
        let mut providers = SCHEMA
            .iter()
            .filter_map(|setting| setting.key.strip_prefix("provider."))
            .filter_map(|rest| rest.split_once('.').map(|(provider, _)| provider))
            .collect::<Vec<_>>();
        providers.sort_unstable();
        providers.dedup();
        providers
            .into_iter()
            .filter_map(|provider| {
                ApprovalPosture::for_provider(&ProviderId::new(provider), None, &defaults)
            })
            .flat_map(|posture| match posture {
                ApprovalPosture::Claude { permission_mode: _ } => vec![PostureSetting {
                    key: keys::PROVIDER_CLAUDE_PERMISSION_MODE,
                    values: every_value(|value| SettingMutation::ProviderClaudePermissionMode {
                        value: Some(value),
                    }),
                }],
                ApprovalPosture::Codex {
                    approval_policy: _,
                    sandbox_mode: _,
                } => vec![
                    PostureSetting {
                        key: keys::PROVIDER_CODEX_APPROVAL_POLICY,
                        values: every_value(|value| SettingMutation::ProviderCodexApprovalPolicy {
                            value: Some(value),
                        }),
                    },
                    PostureSetting {
                        key: keys::PROVIDER_CODEX_SANDBOX_MODE,
                        values: every_value(|value| SettingMutation::ProviderCodexSandboxMode {
                            value: Some(value),
                        }),
                    },
                ],
                ApprovalPosture::Copilot { permissions: _ } => vec![PostureSetting {
                    key: keys::PROVIDER_COPILOT_PERMISSIONS,
                    values: every_value(|value| SettingMutation::ProviderCopilotPermissions {
                        value: Some(value),
                    }),
                }],
                // An ACP Provider's posture is pinned under its own ID, which
                // no compile-time schema names (ADR-0091).
                ApprovalPosture::Acp { .. } | ApprovalPosture::Unknown => Vec::new(),
            })
            .collect()
    }

    /// Every value of the unit enum `T` but the one it reads a value it does
    /// not know as, each as `pin` makes it, read off the names serde knows
    /// its variants by: a value the type gains is among them without being
    /// listed anywhere.
    fn every_value<T: serde::de::DeserializeOwned + PartialEq>(
        pin: fn(T) -> SettingMutation,
    ) -> Vec<SettingMutation> {
        let mut names: &'static [&'static str] = &[];
        let _ = T::deserialize(VariantNames(&mut names));
        assert!(!names.is_empty(), "serde names the variants");
        let unknown = serde_json::from_str::<T>("\"\"").expect("an unknown value reads");
        names
            .iter()
            .map(|name| {
                serde_json::from_value::<T>(name.to_owned().into()).expect("a variant reads")
            })
            .filter(|value| *value != unknown)
            .map(pin)
            .collect()
    }

    /// A deserializer that reads nothing, and keeps the names of the
    /// variants of the enum asked of it.
    struct VariantNames<'a>(&'a mut &'static [&'static str]);

    impl<'de> serde::Deserializer<'de> for VariantNames<'_> {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: serde::de::Visitor<'de>>(
            self,
            _: V,
        ) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("only an enum's variants are read"))
        }

        fn deserialize_enum<V: serde::de::Visitor<'de>>(
            self,
            _: &'static str,
            variants: &'static [&'static str],
            _: V,
        ) -> Result<V::Value, Self::Error> {
            *self.0 = variants;
            Err(serde::de::Error::custom("the variants are read"))
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
            option unit unit_struct newtype_struct seq tuple tuple_struct map struct identifier
            ignored_any
        }
    }

    /// Each posture Setting's choices are the table's rows, no more and no
    /// fewer, each in the table's words and meaning.
    #[test]
    fn every_posture_choice_reads_in_the_words_and_meaning_of_its_row() {
        let mut read = posture_settings()
            .into_iter()
            .flat_map(|posture| {
                setting(posture.key)
                    .values
                    .named()
                    .iter()
                    .map(move |choice| (posture.key, choice.value, choice.plain))
            })
            .collect::<Vec<_>>();
        let mut rows = POSTURE_WORDS
            .into_iter()
            .map(|(key, value, plain)| (key, value, Some(plain)))
            .collect::<Vec<_>>();
        read.sort_by_key(|&(key, value, _)| (key, value));
        rows.sort_by_key(|&(key, value, _)| (key, value));
        assert_eq!(read, rows);
        for (key, value, plain) in POSTURE_WORDS {
            let choice = setting(key)
                .values
                .named()
                .iter()
                .find(|choice| choice.value == value)
                .unwrap_or_else(|| panic!("{key} names {value}"));
            assert_eq!(choice.words(), plain.words);
            assert_eq!(choice.meaning(), Some(plain.meaning));
        }
    }

    /// Every value a Provider's posture can hold is a choice of its Setting
    /// with plain words, so a value a Provider gains cannot reach a reader
    /// bare.
    #[test]
    fn every_posture_value_is_a_choice_with_plain_words() {
        for posture in posture_settings() {
            let named = setting(posture.key).values.named();
            for value in posture.values {
                let choice = named
                    .iter()
                    .find(|choice| choice.mutation() == value)
                    .unwrap_or_else(|| panic!("{value:?} is a choice of {}", posture.key));
                assert!(choice.plain.is_some(), "{value:?} has plain words");
            }
        }
    }

    /// A choice without plain words reads by its spelling, which is how every
    /// choice read before any had them, and has no meaning to show.
    #[test]
    fn a_choice_without_plain_words_reads_by_its_spelling() {
        let bare = SCHEMA
            .iter()
            .flat_map(|setting| setting.values.named())
            .filter(|choice| choice.plain.is_none())
            .collect::<Vec<_>>();
        assert!(!bare.is_empty());
        for choice in bare {
            assert_eq!(choice.words(), choice.value);
            assert_eq!(choice.meaning(), None);
        }
        assert_eq!(
            setting(keys::NOTIFICATIONS_EVENTS)
                .default_choice()
                .map(SettingChoice::words),
            Some("all")
        );
    }

    #[test]
    fn every_setting_group_has_a_sentence_cased_label() {
        let labels: Vec<(SettingGroup, &str)> = SettingGroup::ALL
            .into_iter()
            .map(|group| (group, group.label()))
            .collect();
        assert_eq!(
            labels,
            vec![
                (SettingGroup::Appearance, "Appearance"),
                (SettingGroup::General, "General"),
                (SettingGroup::Transcript, "Transcript"),
                (SettingGroup::Providers, "Providers"),
                (SettingGroup::Integrations, "Integrations"),
                (SettingGroup::SourceControl, "Source control"),
                (SettingGroup::Orchestration, "Orchestration"),
                (SettingGroup::RemoteAccess, "Remote access"),
                (SettingGroup::Experimental, "Experimental"),
            ]
        );
    }

    #[test]
    fn sidekick_access_and_scope_applies_words_cover_all_variants_and_schemas() {
        assert_eq!(SidekickAccess::ReadAndChange.words(), "read and change");
        assert_eq!(
            SidekickAccess::ReadOnly {
                why: "the user chooses",
            }
            .words(),
            "read only, since the user chooses"
        );
        assert_eq!(SidekickAccess::Hidden.words(), "hidden from them");

        assert_eq!(
            SettingScope::EVERY_CLIENT.applies_words(),
            "in every client"
        );
        assert_eq!(SettingScope::TUI.applies_words(), "in the TUI alone");
        assert_eq!(
            SettingScope::DESKTOP.applies_words(),
            "in the desktop app alone"
        );
        assert_eq!(SettingScope::Server.applies_words(), "on the server");

        for descriptor in SCHEMA {
            assert!(
                !descriptor.sidekick.words().is_empty(),
                "{}",
                descriptor.key
            );
            assert!(
                !descriptor.scope.applies_words().is_empty(),
                "{}",
                descriptor.key
            );
            if let SidekickAccess::ReadOnly { why } = descriptor.sidekick {
                assert!(
                    !why.is_empty(),
                    "{} has empty read-only reason",
                    descriptor.key
                );
            }
        }
        for descriptor in ACP_PROVIDER_SCHEMA {
            assert!(
                matches!(descriptor.sidekick, SidekickAccess::ReadOnly { why } if !why.is_empty()),
                "ACP provider setting {} is read-only for sidekicks with a reason",
                descriptor.name
            );
            assert_eq!(descriptor.scope.applies_words(), "on the server");
        }
        assert_eq!(
            AcpProviderSetting::Permissions.descriptor().sidekick,
            APPROVAL_POSTURE_ACCESS
        );
    }

    #[test]
    fn command_auto_expand_false_choice_declares_off_plain_words() {
        let descriptor = setting(keys::TRANSCRIPT_COMMAND_AUTO_EXPAND);
        let choice = descriptor
            .values
            .named()
            .iter()
            .find(|choice| choice.value == "false")
            .expect("transcript.commandAutoExpand names false");
        assert_eq!(choice.words(), "Off");
        assert!(
            choice.meaning().is_some_and(|meaning| !meaning.is_empty()),
            "transcript.commandAutoExpand false choice should declare non-empty plain meaning"
        );
    }

    #[test]
    fn numeric_setting_choice_parse_and_preview_match_schema_validators_and_spellings() {
        let penalty = match setting(keys::COMPACTION_SCHEDULED_MINIMUM_PENALTY).chosen_at() {
            Some(SettingChoiceSurface::Numeric(choice)) => choice,
            _ => panic!("compaction.scheduled.minimumPenalty is Numeric"),
        };
        assert_eq!(penalty.parse("0"), Ok(0));
        assert_eq!(penalty.parse("100"), Ok(100));
        assert_eq!(penalty.parse("250"), Ok(250));
        assert_eq!(penalty.parse("abc"), Err("a whole number of cents"));
        assert_eq!(penalty.parse(""), Err("a whole number of cents"));
        assert_eq!(penalty.parse("100000001"), Err("maximum: 100000000 cents"));
        assert_eq!(penalty.preview("0").as_deref(), Some("$0.00"));
        assert_eq!(penalty.preview("100").as_deref(), Some("$1.00"));
        assert_eq!(penalty.preview("250").as_deref(), Some("$2.50"));
        assert_eq!(penalty.preview("abc"), None);
        assert_eq!(penalty.preview("100000001"), None);

        let settle = match setting(keys::SIDEBAR_AUTO_SETTLE).chosen_at() {
            Some(SettingChoiceSurface::Numeric(choice)) => choice,
            _ => panic!("sidebar.autoSettle is Numeric"),
        };
        assert_eq!(settle.parse("1"), Ok(1));
        assert_eq!(settle.parse("0"), Err("minimum: 1"));
        assert_eq!(settle.preview("1").as_deref(), Some("1 day"));
        assert_eq!(settle.preview("3").as_deref(), Some("3 days"));
        assert_eq!(settle.preview("0"), None);

        let expand = match setting(keys::TRANSCRIPT_COMMAND_AUTO_EXPAND).chosen_at() {
            Some(SettingChoiceSurface::Numeric(choice)) => choice,
            _ => panic!("transcript.commandAutoExpand is Numeric"),
        };
        assert_eq!(expand.parse("0"), Ok(0));
        assert_eq!(expand.parse("250"), Ok(250));
        assert_eq!(expand.parse("-5"), Err("a whole number"));
        assert_eq!(expand.preview("250").as_deref(), Some("250ms"));
        assert_eq!(expand.preview("-5"), None);

        let reclaim = match setting(keys::WORKTREE_AUTO_RECLAIM).chosen_at() {
            Some(SettingChoiceSurface::Numeric(choice)) => choice,
            _ => panic!("worktree.autoReclaim is Numeric"),
        };
        assert_eq!(reclaim.parse("14"), Ok(14));
        assert_eq!(reclaim.parse("0"), Err("minimum: 1"));
        assert_eq!(reclaim.preview("1").as_deref(), Some("1 day"));
        assert_eq!(reclaim.preview("14").as_deref(), Some("14 days"));

        // Pure integer spellings that match `n.to_string()` return `None` from `preview`.
        for key in [
            keys::SERVING_PORT,
            keys::BROKER_MAX_DEPTH,
            keys::BROKER_MAX_CONCURRENT_SUBAGENTS,
        ] {
            let numeric = match setting(key).chosen_at() {
                Some(SettingChoiceSurface::Numeric(choice)) => choice,
                _ => panic!("{key} is Numeric"),
            };
            assert_eq!(numeric.parse("42"), Ok(42), "{key}");
            assert_eq!(numeric.preview("42"), None, "{key}");
            assert_eq!(numeric.preview("not-a-number"), None, "{key}");
        }
        let port = match setting(keys::SERVING_PORT).chosen_at() {
            Some(SettingChoiceSurface::Numeric(choice)) => choice,
            _ => panic!("serving.port is Numeric"),
        };
        assert_eq!(port.parse("65536"), Err("a port from 0 to 65535"));

        let udp_port = match setting(keys::SERVING_UDP_PORT).chosen_at() {
            Some(SettingChoiceSurface::Numeric(choice)) => choice,
            _ => panic!("serving.udpPort is Numeric"),
        };
        assert_eq!(udp_port.parse("0"), Err("a port from 1 to 65535"));
        assert_eq!(udp_port.parse("65536"), Err("a port from 1 to 65535"));
        assert_eq!(udp_port.parse("8443"), Ok(8443));
        assert_eq!(
            (udp_port.pin)(8443),
            SettingMutation::ServingUdpPort {
                value: Some(ServingUdpPort::Fixed(
                    std::num::NonZeroU16::new(8443).unwrap()
                )),
            }
        );
        assert_eq!(
            setting(keys::SERVING_UDP_PORT)
                .default_spelling()
                .as_deref(),
            Some("auto")
        );
    }

    #[test]
    fn interactive_pairing_is_an_experimental_read_only_server_setting_off_by_default() {
        let descriptor = setting(keys::INTERACTIVE_PAIRING);
        assert_eq!(descriptor.key, "interactive_pairing");
        assert_eq!(descriptor.label, "Interactive pairing");
        assert_eq!(descriptor.group, SettingGroup::Experimental);
        assert_eq!(descriptor.scope, SettingScope::Server);
        assert!(
            descriptor
                .description
                .to_ascii_lowercase()
                .contains("independent cryptographic review"),
            "description must explain outstanding independent review: {}",
            descriptor.description
        );
        match descriptor.sidekick {
            SidekickAccess::ReadOnly { why } => {
                assert!(
                    why.to_ascii_lowercase()
                        .contains("independent cryptographic review"),
                    "read-only reason should mention independent review: {why}"
                );
            }
            other => panic!("expected ReadOnly sidekick access, got {other:?}"),
        }
        assert!(!EffectiveSettings::default().interactive_pairing);
        assert_eq!(descriptor.default_spelling().as_deref(), Some("false"));
        assert_eq!(
            descriptor
                .values
                .named()
                .iter()
                .map(|choice| choice.mutation())
                .collect::<Vec<_>>(),
            [
                SettingMutation::InteractivePairing { value: Some(false) },
                SettingMutation::InteractivePairing { value: Some(true) },
            ]
        );
        assert_eq!(
            descriptor.reset,
            SettingMutation::InteractivePairing { value: None }
        );
    }

    fn setting(key: &str) -> &'static SettingDescriptor {
        SCHEMA
            .iter()
            .find(|setting| setting.key == key)
            .unwrap_or_else(|| panic!("{key} is declared"))
    }

    #[test]
    fn serving_hostnames_and_discovery_declare_defaults_and_validate_strictly() {
        let defaults = EffectiveSettings::default();
        assert!(defaults.serving.hostnames.is_empty());
        assert!(defaults.serving.discovery);

        let hostnames = setting(keys::SERVING_HOSTNAMES);
        assert_eq!(hostnames.group, SettingGroup::RemoteAccess);
        assert_eq!(hostnames.sidekick, SidekickAccess::Hidden);
        assert_eq!(hostnames.spelling(&defaults).as_deref(), Some("none"));

        let discovery = setting(keys::SERVING_DISCOVERY);
        assert_eq!(discovery.group, SettingGroup::RemoteAccess);
        assert_eq!(discovery.sidekick, SidekickAccess::Hidden);
        assert_eq!(discovery.spelling(&defaults).as_deref(), Some("true"));

        let list = match hostnames.chosen_at() {
            Some(SettingChoiceSurface::TextList(list)) => list,
            _ => panic!("serving.hostnames must use TextList"),
        };
        assert_eq!(list.max_entries(), Some(MAX_DIRECT_HOSTNAMES));

        let valid = vec![
            "Workstation".to_owned(),
            "Büro.Example.".to_owned(),
            "Edge.Example:443".to_owned(),
            "dual.example:443 (udp 8443)".to_owned(),
            "lab.local".to_owned(),
        ];
        assert_eq!(
            list.accept(valid.clone()),
            Ok(SettingMutation::ServingHostnames { value: Some(valid) })
        );

        assert_eq!(
            list.accept(vec![
                "Workstation.Local".to_owned(),
                "workstation.local".to_owned(),
            ]),
            Ok(SettingMutation::ServingHostnames {
                value: Some(vec!["Workstation.Local".to_owned()])
            })
        );

        for bad in [
            "192.168.1.20",
            "192.168.1.20:7777",
            "[2001:db8::1]:7777",
            "2130706433",
            "0x7f000001",
            "127.1",
            "１２７．０．０．１",
            "https://box.example",
            "user@box.example",
            "box.example/path",
            "box.example:0",
            "box.example:65536",
            "box.example:07777",
        ] {
            assert!(
                !list.admits(bad),
                "serving.hostnames must reject invalid entry {bad:?}"
            );
            assert!(list.accept(vec![bad.to_owned()]).is_err());
        }

        let sixteen: Vec<String> = (1..=16).map(|n| format!("host{n}.example")).collect();
        assert!(list.accept(sixteen).is_ok());
        let seventeen: Vec<String> = (1..=17).map(|n| format!("host{n}.example")).collect();
        assert!(list.accept(seventeen).is_err());
    }
}
