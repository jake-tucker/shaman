//! Settings and the Config Documents that pin them.
//!
//! The schema is compile-time, and what every Client reads of it — each
//! Setting's key, label, values and the change each sends, its scope and so
//! which kind of Client it governs, and what a Sidekick may do with it — is
//! declared once in `shaman-protocol`'s [`settings`](crate::protocol::settings).
//! What only the Server needs of a Setting is declared here beside it, by the
//! mutation that resets it: how a pinned JSON value becomes a typed field of
//! [`EffectiveSettings`], and what becomes of an outside edit. The loader
//! collapses an ordered stack of Config Documents (depth one today;
//! project-level documents later are additive) into one [`SettingsSnapshot`]
//! and never lets a configuration problem stop the server: a file that fails to
//! parse is ignored whole, an unknown or mistyped key is ignored alone, an entry
//! a list Setting does not take is ignored alone while the rest of the list
//! stands, and every ignore becomes a diagnostic naming the file, the key path,
//! and the reason.
//!
//! Beside the schema's Settings, the loader reads what a document pins under
//! `provider.<id>` for any ID an ACP Provider may take (ADR-0091), whether or
//! not this machine has that Provider: [`AcpProviderEntry`] declares what the
//! Server needs of each of those Settings, as `server_declaration` does of the
//! schema's.
//!
//! The Server also spells every value in force as a Config Document would and
//! takes a value spelled so back as a typed pin, so the Broker's Settings Tools
//! read the schema's Sidekick access alongside the Server's spelling here and a
//! new Setting reaches them by being declared.
//!
//! The server is also the only writer. A typed mutation becomes a
//! format-preserving CST edit of the winning Config Document, so a user's key
//! order, spacing, and comments survive an edit Shaman makes; the file it leaves
//! behind is then reloaded, which keeps the file — not an in-memory shadow of
//! it — the source of truth for the Settings it pins. What is in force is another
//! matter once anything else edits the document, since that takes effect at the
//! next start, save for a Setting declaring [`OutsideEdit::Followed`] (ADR 0067):
//! the two may then differ until that start, and a diagnostic says so of each
//! key.

use std::{
    borrow::Cow,
    fmt, fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use jsonc_parser::{
    ParseOptions,
    cst::{CstInputValue, CstNode, CstObject, CstObjectProp, CstRootNode},
};
use serde_json::{Map, Value};

mod acp_providers;

/// The table and the group every Setting keeps company with, as the TUI's
/// rendering tests name them here.
pub use crate::protocol::settings::{SCHEMA, SettingGroup, SidekickAccess};
use crate::protocol::{
    AcpProviderPin, AgentSelection, BrokerForgeWrites, ClaudePermissionMode, CodexApprovalPolicy,
    CodexSandboxMode, CopilotPermissions, DerivationErrand, EffectiveSettings, ModelId,
    ModelOptionChoiceId, ModelOptionId, ModelOptionSelection, ModelOptionValue,
    NATIVE_PROVIDER_IDS, ProviderId, SettingMutation, SettingScope, SettingsDiagnostic,
    SettingsDiagnosticSeverity, SettingsSnapshot, holdable_relay_addresses,
    settings::{
        MINIMUM_BROKER_CAP, MINIMUM_SIDE_COLUMN_WIDTH, SERVING_HOSTNAMES_LIST, SERVING_RELAYS_LIST,
        SettingChoice, SettingDescriptor, TextListSettingChoice, WORKSPACE_ROOTS_LIST,
        WRITING_STYLE_INSTRUCTIONS_TEXT, keys::*,
    },
};
pub use acp_providers::AcpProviderEntry;

/// The Config Document Shaman prefers when both accepted names exist.
pub const PRIMARY_CONFIG_FILE: &str = "shaman.jsonc";
/// Accepted when the primary file is absent; parsed just as leniently.
pub const FALLBACK_CONFIG_FILE: &str = "shaman.json";

/// What a Config Document that does not exist yet is edited as.
const EMPTY_DOCUMENT: &str = "{}\n";

/// What becomes of a Setting's value when something other than this Server
/// edits its Config Document while the Server runs (ADR 0067), which every
/// Setting declares beside what a Sidekick may do with it. That something may be
/// an Agent, which is why a Setting's own author has to choose: nothing an Agent
/// writes to the file takes effect at once unless the Setting says so.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutsideEdit {
    /// It takes effect at the next start, and meanwhile a diagnostic says the
    /// document differs. Almost every Setting: a change takes effect when this
    /// Server makes it, which the panel and a Sidekick's Tool both go through.
    AtNextStart,
    /// It is followed as the Server next looks. Only for a Setting that
    /// neither opens this machine nor widens what an Agent may do, whatever it
    /// holds: anything an Agent can write to the file, it gets at once.
    Followed,
}

/// The namespaces reserved for the Settings governing Serving and Pairing:
/// whether, where and to whom this Server opens itself to other machines'
/// Servers. Every Setting keyed under one is [`SidekickAccess::Hidden`], and a
/// key there is refused a Sidekick whether or not a Setting has it, which
/// tells a Sidekick nothing of which ones do.
const SERVING_AND_PAIRING: [&str; 2] = ["serving", "pairing"];

/// Whether `key` lies in a namespace reserved for the Settings governing
/// Serving and Pairing, whatever its case, so a Sidekick is refused it whether
/// or not a Setting has it.
pub fn is_reserved_for_serving_and_pairing(key: &str) -> bool {
    let namespace = key.split('.').next().unwrap_or(key);
    SERVING_AND_PAIRING
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(namespace))
}

/// What a Setting made of a value a Config Document pins.
#[derive(Debug, Eq, PartialEq)]
enum Applied {
    /// The value is in force, whole.
    Whole,
    /// The value is in force without the entries of it the Setting ignored,
    /// each alone, as a list Setting ignores an entry it does not accept: why
    /// each was ignored, naming it, in the words a diagnostic gives.
    Partly(Vec<String>),
    /// The value is none the Setting accepts, which leaves its typed field as
    /// it was.
    Refused,
}

/// What the Server declares of a Setting beside what `shaman-protocol` does:
/// what becomes of an outside edit of its Config Document, and how a value a
/// Config Document pins becomes its typed field.
#[derive(Clone, Copy)]
struct ServerDeclaration {
    /// What becomes of an edit of its Config Document by anything but this
    /// Server.
    outside_edit: OutsideEdit,
    /// Writes a pinned JSON value into the typed field it governs, and reports
    /// whether it took the value whole, took it without entries it ignored, or
    /// refused it as none of the accepted ones.
    apply: fn(&mut EffectiveSettings, &Value) -> Applied,
}

/// What the Server declares of `setting`, found by the mutation that resets it,
/// which is the Setting's own: every Setting has a variant of
/// [`SettingMutation`], so one the Server declares nothing of cannot be built.
///
/// This is one of three switches over [`SettingMutation`], beside
/// `shaman-protocol`'s reading of a Setting's value in force
/// ([`SettingDescriptor::in_force`]) and [`pin_for`]'s spelling of a pin, and
/// the compiler holds each to every variant. That they agree of each Setting is
/// held by tests: `every_setting_resets_through_a_mutation_of_its_own` in
/// `shaman-protocol` that no two Settings share a variant,
/// `resetting_a_setting_unpins_the_key_that_setting_owns` that a reset pins the
/// Setting's own key, and `every_settings_value_is_carried_whole_by_its_own_spelling`
/// and `every_value_in_force_reads_as_its_pin_and_pins_back_to_itself` that what
/// is read here is the field the value in force is read from.
fn server_declaration(setting: &SettingDescriptor) -> ServerDeclaration {
    match setting.reset {
        SettingMutation::AppearanceTheme { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |theme| {
                    settings.appearance.theme = theme;
                })
            },
        },
        SettingMutation::AppearanceMode { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |mode| {
                    settings.appearance.mode = mode;
                })
            },
        },
        SettingMutation::AppearanceLandingPage { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |landing_page| {
                    settings.appearance.landing_page = landing_page;
                })
            },
        },
        SettingMutation::AppearanceShowIcons { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |show_icons| {
                    settings.appearance.show_icons = show_icons;
                })
            },
        },
        SettingMutation::TranscriptDefaultFoldPosture { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |posture| {
                    settings.transcript.default_fold_posture = posture;
                })
            },
        },
        SettingMutation::TranscriptGroups { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |groups| {
                    settings.transcript.groups = groups;
                })
            },
        },
        SettingMutation::TranscriptReasoningVisibility { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |visibility| {
                    settings.transcript.reasoning_visibility = visibility;
                })
            },
        },
        SettingMutation::TranscriptToolCallVisibility { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |visibility| {
                    settings.transcript.tool_call_visibility = visibility;
                })
            },
        },
        SettingMutation::TranscriptCommandAutoExpand { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |command_auto_expand| {
                    settings.transcript.command_auto_expand = command_auto_expand;
                })
            },
        },
        SettingMutation::TranscriptImagePreviews { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |image_previews| {
                    settings.transcript.image_previews = image_previews;
                })
            },
        },
        SettingMutation::TranscriptCompactProgress { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |compact_progress| {
                    settings.transcript.compact_progress = compact_progress;
                })
            },
        },
        SettingMutation::SessionContentWidth { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |content_width| {
                    settings.session.content_width = content_width;
                })
            },
        },
        SettingMutation::DerivationErrand { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| match derivation_errand_pinned(value) {
                Some(errand) => {
                    settings.derivation.errand = errand;
                    Applied::Whole
                }
                None => Applied::Refused,
            },
        },
        SettingMutation::SidebarInitialVisibility { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |visibility| {
                    settings.sidebar.initial_visibility = visibility;
                })
            },
        },
        SettingMutation::SidebarInitialWidth { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                let Some(width) = side_column_width(value) else {
                    return Applied::Refused;
                };
                settings.sidebar.initial_width = width;
                Applied::Whole
            },
        },
        SettingMutation::SidebarInitialScope { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |scope| {
                    settings.sidebar.initial_scope = scope;
                })
            },
        },
        SettingMutation::SidebarRowDensity { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |density| {
                    settings.sidebar.row_density = density;
                })
            },
        },
        SettingMutation::SidebarAutoSettle { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |auto_settle| {
                    settings.sidebar.auto_settle = auto_settle;
                })
            },
        },
        SettingMutation::AsideInitialVisibility { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |visibility| {
                    settings.aside.initial_visibility = visibility;
                })
            },
        },
        SettingMutation::AsideInitialWidth { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                let Some(width) = side_column_width(value) else {
                    return Applied::Refused;
                };
                settings.aside.initial_width = width;
                Applied::Whole
            },
        },
        SettingMutation::TextSelectionCopy { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| apply_value(value, |copy| settings.text_selection.copy = copy),
        },
        SettingMutation::TextSelectionPlainText { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |plain_text| {
                    settings.text_selection.plain_text = plain_text
                })
            },
        },
        SettingMutation::ComposerCollapsePastes { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |collapse_pastes| {
                    settings.composer.collapse_pastes = collapse_pastes;
                })
            },
        },
        SettingMutation::NotificationsEvents { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |events| {
                    settings.notifications.events = events;
                })
            },
        },
        SettingMutation::WorktreeAutoReclaim { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |auto_reclaim| {
                    settings.worktree.auto_reclaim = auto_reclaim;
                })
            },
        },
        SettingMutation::WorktreeAfterCreation { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |after_creation| {
                    settings.worktree.after_creation = after_creation;
                })
            },
        },
        SettingMutation::WorktreeNewForIssues { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |new_for_issues| {
                    settings.worktree.new_for_issues = new_for_issues;
                })
            },
        },
        SettingMutation::SourceControlWritingStyle { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |style| {
                    settings.source_control.writing_style = style;
                })
            },
        },
        SettingMutation::SourceControlWritingStyleInstructions { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| match value.as_str() {
                Some(text) if WRITING_STYLE_INSTRUCTIONS_TEXT.refusal(text).is_none() => {
                    settings.source_control.writing_style_instructions =
                        WRITING_STYLE_INSTRUCTIONS_TEXT.normalized(text);
                    Applied::Whole
                }
                _ => Applied::Refused,
            },
        },
        SettingMutation::WorkspaceRoots { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_list(
                    WORKSPACE_ROOTS_LIST,
                    EntryNamed::AsSpelled,
                    value,
                    |roots| {
                        settings.workspace.roots = roots;
                    },
                )
            },
        },
        SettingMutation::ProviderCodexEnabled { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.provider.codex.enabled = enabled;
                })
            },
        },
        SettingMutation::ProviderCodexReasoningSummary { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |detail| {
                    settings.provider.codex.reasoning_summary = detail;
                })
            },
        },
        SettingMutation::ProviderCodexApprovalPolicy { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_known_value(value, CodexApprovalPolicy::Unknown, |policy| {
                    settings.provider.codex.approval_policy = policy;
                })
            },
        },
        SettingMutation::ProviderCodexSandboxMode { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_known_value(value, CodexSandboxMode::Unknown, |mode| {
                    settings.provider.codex.sandbox_mode = mode;
                })
            },
        },
        SettingMutation::ProviderCopilotEnabled { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.provider.copilot.enabled = enabled;
                })
            },
        },
        SettingMutation::ProviderCopilotPermissions { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_known_value(value, CopilotPermissions::Unknown, |permissions| {
                    settings.provider.copilot.permissions = permissions;
                })
            },
        },
        SettingMutation::ProviderClaudeEnabled { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.provider.claude.enabled = enabled;
                })
            },
        },
        SettingMutation::ProviderClaudePermissionMode { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_known_value(value, ClaudePermissionMode::Unknown, |mode| {
                    settings.provider.claude.permission_mode = mode
                })
            },
        },
        // An ACP Provider's Settings are one for every ID an ACP Provider may
        // take, so none is in the schema: `acp_providers::declaration`
        // declares them, as this declares the schema's. A descriptor's reset
        // names its own Setting, so none is this, which
        // `no_setting_of_the_schema_resets_through_an_acp_providers_pin` holds.
        SettingMutation::ProviderAcp { .. } => {
            unreachable!("no Setting of the schema resets through an ACP provider's pin")
        }
        SettingMutation::ServingEnabled { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.serving.enabled = enabled;
                })
            },
        },
        SettingMutation::ServingListener { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |listener| {
                    settings.serving.listener = listener;
                })
            },
        },
        SettingMutation::ServingPort { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |port| {
                    settings.serving.port = port;
                })
            },
        },
        SettingMutation::ServingUdpPort { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |udp_port| {
                    settings.serving.udp_port = udp_port;
                })
            },
        },
        SettingMutation::ServingBindAddress { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |address| {
                    settings.serving.bind_address = address;
                })
            },
        },
        SettingMutation::ServingRelays { .. } => ServerDeclaration {
            // A pin is an entry and nothing more: it opens nothing and widens nothing,
            // which is what rollouts rely on being live for.
            outside_edit: OutsideEdit::Followed,
            apply: |settings, value| {
                apply_list(SERVING_RELAYS_LIST, EntryNamed::ByPlace, value, |relays| {
                    settings.serving.relays = holdable_relay_addresses(relays);
                })
            },
        },
        SettingMutation::ServingHostnames { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_serving_hostnames(value, &mut settings.serving.hostnames)
            },
        },
        SettingMutation::ServingDiscovery { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |discovery| {
                    settings.serving.discovery = discovery;
                })
            },
        },
        SettingMutation::NetworkMapTailscale { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |tailscale| {
                    settings.network_map.tailscale = tailscale;
                })
            },
        },
        SettingMutation::ForgeHosts { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| apply_forge_hosts(value, &mut settings.forge.hosts),
        },
        SettingMutation::ServerDescription { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::Followed,
            apply: |settings, value| match value.as_str() {
                Some(raw) => {
                    use crate::protocol::settings::MAX_SERVER_DESCRIPTION_CHARS;
                    let normalized = crate::protocol::one_line_description(raw);
                    if normalized.chars().count() > MAX_SERVER_DESCRIPTION_CHARS {
                        return Applied::Refused;
                    }
                    settings.server.description = normalized;
                    Applied::Whole
                }
                None => Applied::Refused,
            },
        },
        SettingMutation::BrokerEnabled { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.broker.enabled = enabled;
                })
            },
        },
        SettingMutation::BrokerCrossWorkspaceSubagents { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.broker.cross_workspace_subagents = enabled;
                })
            },
        },
        SettingMutation::BrokerForgeWrites { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            // Whoever pins it means to hold Agents to something, so a value
            // misspelled holds them to the least rather than to nothing.
            apply: |settings, value| match serde_json::from_value::<BrokerForgeWrites>(
                value.clone(),
            ) {
                Ok(writes) if serde_json::to_value(writes).is_ok_and(|said| said == *value) => {
                    settings.broker.forge_writes = writes;
                    Applied::Whole
                }
                _ => {
                    settings.broker.forge_writes = BrokerForgeWrites::ReadOnly;
                    Applied::Partly(vec![
                        "read as readOnly because its value is not \"full\", \
                         \"noMergeOrApprove\", or \"readOnly\""
                            .to_owned(),
                    ])
                }
            },
        },
        SettingMutation::BrokerMaxDepth { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                let Some(depth) = broker_cap(value) else {
                    return Applied::Refused;
                };
                settings.broker.max_depth = depth;
                Applied::Whole
            },
        },
        SettingMutation::BrokerSubagentInactivityTimeout { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |timeout| {
                    settings.broker.subagent_inactivity_timeout = timeout
                })
            },
        },
        SettingMutation::BrokerMaxConcurrentSubagents { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                let Some(count) = broker_cap(value) else {
                    return Applied::Refused;
                };
                settings.broker.max_concurrent_subagents = count;
                Applied::Whole
            },
        },
        SettingMutation::ProviderCopilotFusionTiers { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.provider.copilot.fusion_tiers = enabled;
                })
            },
        },
        SettingMutation::CompactionScheduledEnabled { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.compaction.scheduled.enabled = enabled;
                })
            },
        },
        SettingMutation::CompactionScheduledMinimumPenalty { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |minimum_penalty| {
                    settings.compaction.scheduled.minimum_penalty = minimum_penalty;
                })
            },
        },
        SettingMutation::CompactionScheduledSessions { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |sessions| {
                    settings.compaction.scheduled.sessions = sessions;
                })
            },
        },
        // A change through `POST /v1/settings` is followed at once by the
        // updater; an outside edit waits for the next start (ADR-0099).
        SettingMutation::UpdatesMode { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |mode| {
                    settings.updates.mode = mode;
                })
            },
        },
        // A change through `POST /v1/settings` takes effect immediately,
        // aborting any pending interactive pairing exchange when turned off; an
        // outside edit waits for the next start so an agent cannot enable it
        // silently via the Config Document (ADR-0067, ADR-0118).
        SettingMutation::InteractivePairing { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |enabled| {
                    settings.interactive_pairing = enabled;
                })
            },
        },
        // A change through `POST /v1/settings` takes effect immediately for
        // Broker discovery, invocation, and preview browser preparation; an
        // outside edit waits for the next start.
        SettingMutation::VisualsPreviewBrowser { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |mode| {
                    settings.visuals.preview_browser = mode;
                })
            },
        },
        // A change through `POST /v1/settings` applies live to open visuals; an
        // outside edit waits for the next start.
        SettingMutation::VisualsDisplay { .. } => ServerDeclaration {
            outside_edit: OutsideEdit::AtNextStart,
            apply: |settings, value| {
                apply_value(value, |mode| {
                    settings.visuals.display = mode;
                })
            },
        },
    }
}

/// The Server's side of a Setting, a Client Setting's as much as a Server
/// Setting's: what the Server reads of it beside what every Client does, which
/// is what becomes of an outside edit and its values as a Config Document
/// spells them.
pub trait ServerSide {
    /// What becomes of an edit of its Config Document by anything but this
    /// Server.
    fn outside_edit(&self) -> OutsideEdit;

    /// The value in force, as a Config Document spells it: the JSON a pin of
    /// it would write, which [`Self::pin`] takes back. Unlike
    /// [`SettingDescriptor::spelling`], which is drawn for a reader, this is
    /// what one would type.
    fn value(&self, settings: &EffectiveSettings) -> Value;

    /// The pin putting `value` — spelled as a Config Document spells it — in
    /// force, or `None` where the Setting does not accept it, judged exactly
    /// as the loader judges a value a Config Document pins; [`Self::expected`]
    /// says what it accepts instead.
    fn pin(&self, value: &Value) -> Option<SettingMutation>;

    /// The accepted values, phrased for a diagnostic's "why" clause — and for
    /// a Sidekick, as what to type instead of a value it was refused. Read off
    /// the Setting's own values, so one that grows a value cannot leave a
    /// diagnostic still naming the old set. An Open Setting's description of
    /// what else it takes stands as the last item, which is the only truthful
    /// thing to say where there is no word to tell the reader to type.
    fn expected(&self) -> String;
}

impl ServerSide for SettingDescriptor {
    fn outside_edit(&self) -> OutsideEdit {
        server_declaration(self).outside_edit
    }

    fn value(&self, settings: &EffectiveSettings) -> Value {
        pin_for(&self.in_force(settings))
            .1
            .expect("a value in force always pins one")
    }

    fn pin(&self, value: &Value) -> Option<SettingMutation> {
        let mut accepted = EffectiveSettings::default();
        (apply(self, &mut accepted, value) == Applied::Whole).then(|| self.in_force(&accepted))
    }

    fn expected(&self) -> String {
        let mut values = self.values.named().iter().map(spelled).collect::<Vec<_>>();
        values.extend(self.accepts_unnamed().map(Cow::into_owned));
        match values.split_last() {
            None => "a value this setting accepts".to_owned(),
            Some((last, [])) => last.clone(),
            Some((last, [first])) => format!("one of {first} or {last}"),
            Some((last, rest)) => format!("one of {}, or {last}", rest.join(", ")),
        }
    }
}

/// A Setting as a Sidekick's Tools meet it (ADR-0043): one of the schema's,
/// or one of an ACP Provider's. What it is told of one is [`Self::told`],
/// which is each Setting's own spelling for a Sidekick, so a Tool has no way
/// to tell a Sidekick more than the Setting allows: nothing at all of one
/// [`SidekickAccess::Hidden`], and of an ACP Provider's definition its `env`
/// by names alone.
pub trait SidekickSetting: Send + Sync {
    fn key(&self) -> Cow<'static, str>;
    fn label(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn group(&self) -> SettingGroup;
    fn scope(&self) -> SettingScope;
    /// What a Sidekick may do with this Setting.
    fn access(&self) -> SidekickAccess;
    /// The value in force as a Sidekick is told it, spelled as a Config
    /// Document spells it, save what the Setting tells no Sidekick.
    fn told(&self, settings: &EffectiveSettings) -> Value;
    /// Shaman's built-in value of it, told as [`Self::told`] tells one.
    fn told_default(&self) -> Value;
    /// The change taking its pin out.
    fn reset(&self) -> SettingMutation;
    /// The pin putting `value` in force, or `None` where it is refused.
    fn pin_from(&self, value: &Value) -> Option<SettingMutation>;
    /// What it accepts, as a diagnostic phrases it.
    fn accepts(&self) -> String;
}

impl SidekickSetting for &'static SettingDescriptor {
    fn key(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.key)
    }

    fn label(&self) -> &'static str {
        self.label
    }

    fn description(&self) -> &'static str {
        self.description
    }

    fn group(&self) -> SettingGroup {
        self.group
    }

    fn scope(&self) -> SettingScope {
        self.scope
    }

    fn access(&self) -> SidekickAccess {
        self.sidekick
    }

    /// The value in force, or `null` for a Setting hidden from every
    /// Sidekick.
    fn told(&self, settings: &EffectiveSettings) -> Value {
        match self.sidekick {
            SidekickAccess::Hidden => Value::Null,
            SidekickAccess::ReadAndChange | SidekickAccess::ReadOnly { .. } => self.value(settings),
        }
    }

    fn told_default(&self) -> Value {
        self.told(&EffectiveSettings::default())
    }

    fn reset(&self) -> SettingMutation {
        self.reset.clone()
    }

    fn pin_from(&self, value: &Value) -> Option<SettingMutation> {
        self.pin(value)
    }

    fn accepts(&self) -> String {
        self.expected()
    }
}

/// Writes `value`, as a Config Document pins it, into `setting`'s typed field
/// of `settings`.
fn apply(setting: &SettingDescriptor, settings: &mut EffectiveSettings, value: &Value) -> Applied {
    (server_declaration(setting).apply)(settings, value)
}

/// The JSON `choice`'s pin writes into a Config Document, which is what the
/// loader reads back.
fn pinned_json(choice: &SettingChoice) -> Value {
    pin_for(&choice.mutation())
        .1
        .expect("a setting's choice always pins a value")
}

/// `choice` as a message naming it spells it: quoted when a Config Document
/// spells it as a JSON string, bare when the document spells it as a literal
/// such as `true`. Telling the reader what to type is the whole job of the
/// diagnostic this feeds, so the quoting is not cosmetic.
fn spelled(choice: &SettingChoice) -> String {
    match pinned_json(choice) {
        Value::String(_) => format!("{:?}", choice.value),
        _ => choice.value.to_owned(),
    }
}

/// How a diagnostic names an entry of a list it ignored.
#[derive(Clone, Copy)]
enum EntryNamed {
    /// As the document spells it.
    AsSpelled,
    /// By its place in the list alone: an entry of a list kept out of the Log,
    /// every diagnostic reaching it, which may hold what was never meant to be
    /// written down.
    ByPlace,
}

/// Writes the entries of a list a Config Document pins that `list` takes,
/// ignoring each other entry alone and saying why, naming it as `named` says.
/// A value that is no list at all is refused whole. The entries are held to
/// the rule the settings panel's editor holds them to, so the editor and the
/// document can never disagree about one.
fn apply_list(
    list: TextListSettingChoice,
    named: EntryNamed,
    value: &Value,
    write: impl FnOnce(Vec<String>),
) -> Applied {
    let Value::Array(entries) = value else {
        return Applied::Refused;
    };
    let mut ignored = Vec::new();
    let taken = entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            Value::String(text) if list.admits(text) => Some(text.clone()),
            refused => {
                let fault = list.fault(refused.as_str());
                let named = match named {
                    EntryNamed::ByPlace => format!("entry {}", index + 1),
                    EntryNamed::AsSpelled => format!("the entry {refused}"),
                };
                ignored.push(format!("ignored {named} because it {fault}"));
                None
            }
        })
        .collect();
    write(taken);
    if ignored.is_empty() {
        Applied::Whole
    } else {
        Applied::Partly(ignored)
    }
}

/// Validates `serving.hostnames` from a Config Document using `#506`'s shared
/// hostname parser, preserving first display spelling while deduplicating by
/// canonical ASCII + port mode and capping at `MAX_DIRECT_HOSTNAMES` (16).
fn apply_serving_hostnames(value: &Value, hostnames: &mut Vec<String>) -> Applied {
    let Value::Array(entries) = value else {
        return Applied::Refused;
    };
    let mut ignored = Vec::new();
    let mut taken = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (index, entry) in entries.iter().enumerate() {
        let Some(text) = entry.as_str() else {
            let fault = SERVING_HOSTNAMES_LIST.fault(None);
            ignored.push(format!("ignored entry {} because it {fault}", index + 1));
            continue;
        };
        let spec = match crate::protocol::HostnameSpec::parse(text) {
            Ok(spec) => spec,
            Err(error) => {
                ignored.push(format!(
                    "ignored entry {} because it cannot be used: {error}",
                    index + 1
                ));
                continue;
            }
        };
        if !seen.insert(spec.canonical_key()) {
            ignored.push(format!(
                "ignored entry {} because an earlier entry already names the same hostname",
                index + 1
            ));
            continue;
        }
        if taken.len() >= crate::protocol::MAX_DIRECT_HOSTNAMES {
            ignored.push(format!(
                "ignored entry {} because at most {} serving hostnames are allowed",
                index + 1,
                crate::protocol::MAX_DIRECT_HOSTNAMES
            ));
            continue;
        }
        taken.push(spec.to_string());
    }
    *hostnames = taken;
    if ignored.is_empty() {
        Applied::Whole
    } else {
        Applied::Partly(ignored)
    }
}

/// Takes the Forge Hosts a Config Document names, each by its host's name,
/// ignoring alone each entry whose name is no bare host name, names a host an
/// earlier entry named however its port is spelled, or whose value is no
/// host's configuration: a token among them, say, which is never kept there.
fn apply_forge_hosts(
    value: &Value,
    hosts: &mut std::collections::BTreeMap<String, crate::protocol::ForgeHostConfig>,
) -> Applied {
    let Value::Object(entries) = value else {
        return Applied::Refused;
    };
    let mut ignored = Vec::new();
    let mut taken = std::collections::BTreeMap::new();
    for (name, entry) in entries {
        let Some(host) = crate::protocol::forge_host_name(name) else {
            ignored.push(format!(
                "ignored {name:?} because it is not a bare host name"
            ));
            continue;
        };
        // `ghe.corp:443` and `ghe.corp` are one host: the first to name it
        // stands, and a later one is said to be ignored rather than replacing
        // it unseen.
        if taken.contains_key(&host) {
            ignored.push(format!(
                "ignored {name:?} because an earlier entry already names the host {host}"
            ));
            continue;
        }
        match serde_json::from_value::<crate::protocol::ForgeHostConfig>(entry.clone()) {
            Ok(config) => match config.normalized() {
                Ok(config) => {
                    taken.insert(host, config);
                }
                Err(why) => ignored.push(format!("ignored {name:?} because {why}")),
            },
            Err(_) => ignored.push(format!(
                "ignored {name:?} because it is not a host's enabled, preferredUser and sshAliases"
            )),
        }
    }
    *hosts = taken;
    if ignored.is_empty() {
        Applied::Whole
    } else {
        Applied::Partly(ignored)
    }
}

/// Takes a side column's launch width from a Config Document, refusing one
/// below the columns' floor.
fn side_column_width(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .filter(|width| *width >= MINIMUM_SIDE_COLUMN_WIDTH)
}

/// Takes a Broker cap from a Config Document, refusing one below the least cap
/// or past the most the count it is kept in can hold.
fn broker_cap(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|cap| u32::try_from(cap).ok())
        .filter(|cap| *cap >= MINIMUM_BROKER_CAP)
}

fn apply_value<T: serde::de::DeserializeOwned>(value: &Value, write: impl FnOnce(T)) -> Applied {
    match serde_json::from_value(value.clone()) {
        Ok(value) => {
            write(value);
            Applied::Whole
        }
        Err(_) => Applied::Refused,
    }
}

/// As [`apply_value`], for a closed set the wire reads tolerantly: a value of
/// a kind this build does not know reads there as `unknown`, its fallback, and
/// is refused here, in a document written by hand, as any other misspelling.
fn apply_known_value<T: serde::de::DeserializeOwned + PartialEq>(
    value: &Value,
    unknown: T,
    write: impl FnOnce(T),
) -> Applied {
    match serde_json::from_value::<T>(value.clone()) {
        Ok(read) if read != unknown => {
            write(read);
            Applied::Whole
        }
        _ => Applied::Refused,
    }
}

/// The derivation Errand a Config Document pins as `value`, and `None` where
/// it pins none a reader could take. A document is written by hand, so it is
/// read strictly where the wire's spelling of the same value passes over a
/// field it does not know (ADR-0078): a key misspelt in a pinned Agent
/// Selection is told of rather than dropped.
fn derivation_errand_pinned(value: &Value) -> Option<DerivationErrand> {
    match serde_json::from_value::<DerivationErrandDocument>(value.clone()).ok()? {
        // The words are the wire's own, written down once there.
        DerivationErrandDocument::Named(word) => serde_json::from_value(Value::String(word)).ok(),
        DerivationErrandDocument::Pinned(selection) => {
            Some(DerivationErrand::Pinned(selection.into()))
        }
    }
}

/// How a Config Document spells a derivation Errand: a word, or an Agent
/// Selection written plainly.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum DerivationErrandDocument {
    Named(String),
    Pinned(AgentSelectionDocument),
}

/// An [`AgentSelection`] as a Config Document pins one, holding nothing else.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentSelectionDocument {
    provider: ProviderId,
    model: ModelId,
    options: Vec<ModelOptionSelectionDocument>,
}

/// A [`ModelOptionSelection`] as a Config Document pins one, holding nothing
/// else.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelOptionSelectionDocument {
    id: ModelOptionId,
    value: ModelOptionValueDocument,
}

/// A [`ModelOptionValue`] as a Config Document pins one, holding nothing
/// else.
#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ModelOptionValueDocument {
    Select { choice: ModelOptionChoiceId },
    Toggle { enabled: bool },
}

impl From<AgentSelectionDocument> for AgentSelection {
    fn from(document: AgentSelectionDocument) -> Self {
        Self {
            provider: document.provider,
            model: document.model,
            options: document
                .options
                .into_iter()
                .map(|option| ModelOptionSelection {
                    id: option.id,
                    value: match option.value {
                        ModelOptionValueDocument::Select { choice } => {
                            ModelOptionValue::Select { choice }
                        }
                        ModelOptionValueDocument::Toggle { enabled } => {
                            ModelOptionValue::Toggle { enabled }
                        }
                    },
                })
                .collect(),
        }
    }
}

/// The Config Document stack the server reads and — as the file's only writer
/// — edits. Cloneable so every request handler shares the one root and the one
/// writer, which makes each read–edit–write of the document the atomic unit
/// even while handlers run concurrently.
#[derive(Clone)]
pub struct ConfigDocuments {
    /// `None` when no config root resolved: Shaman runs on built-in defaults and
    /// has nowhere to pin a Setting.
    root: Option<PathBuf>,
    writer: Arc<Mutex<()>>,
}

impl ConfigDocuments {
    pub fn new(root: Option<&Path>) -> Self {
        Self {
            root: root.map(Path::to_path_buf),
            writer: Arc::new(Mutex::new(())),
        }
    }

    /// Collapses the stack into the effective-settings snapshot.
    pub fn load(&self) -> SettingsSnapshot {
        load(self.root.as_deref())
    }

    /// What the filesystem says of the stack's documents now, without reading
    /// one, for telling cheaply whether reading them could say anything new.
    pub fn stamps(&self) -> DocumentStamps {
        DocumentStamps(self.root.as_deref().map_or_else(Vec::new, |root| {
            [PRIMARY_CONFIG_FILE, FALLBACK_CONFIG_FILE]
                .map(|name| DocumentStamp::of(&root.join(name)))
                .into()
        }))
    }

    /// What is to be in force once the stack has been read again by anything
    /// other than a change of this Server's: only what the Settings declaring
    /// [`OutsideEdit::Followed`] say, and `in_force` for the rest.
    pub fn read_again(&self, in_force: &SettingsSnapshot) -> SettingsSnapshot {
        next_in_force(in_force, self.load(), &[])
    }

    /// Why [`Self::mutate`] would refuse `mutation` whatever the document
    /// says, where it would: it pins what the loader would not read back. So
    /// a change of several Settings can refuse whole before it writes any.
    pub fn refusal(mutation: &SettingMutation) -> Option<SettingsMutationError> {
        let reason = match mutation {
            SettingMutation::SourceControlWritingStyleInstructions { value: Some(text) } => {
                WRITING_STYLE_INSTRUCTIONS_TEXT.refusal(text)
            }
            mutation => acp_providers::refusal(mutation),
        }?;
        Some(SettingsMutationError::Refused {
            key: pin_for(mutation).0.into_owned(),
            reason,
        })
    }

    /// Applies one typed mutation to the winning Config Document — creating
    /// the document, and any intermediate objects, when they are missing — and
    /// returns what is then to be in force: what the mutation changed, as the
    /// reloaded stack reads it, what is followed, and `in_force` for the rest.
    /// So an edit of the document by anything else is not adopted by a change
    /// of some other Setting, which a Sidekick able to write the file could
    /// otherwise have widen its own Approval Posture (ADR 0067).
    pub fn mutate(
        &self,
        mutation: &SettingMutation,
        in_force: &SettingsSnapshot,
    ) -> Result<SettingsSnapshot, SettingsMutationError> {
        self.mutate_together(std::slice::from_ref(mutation), in_force)
    }

    /// Applies every one of `mutations` as [`Self::mutate`] applies one, in a
    /// single write of the document: each is judged first, so the document
    /// takes them all or, refusing any, none.
    pub fn mutate_together(
        &self,
        mutations: &[SettingMutation],
        in_force: &SettingsSnapshot,
    ) -> Result<SettingsSnapshot, SettingsMutationError> {
        let Some(root) = self.root.as_deref() else {
            return Err(SettingsMutationError::NoConfigRoot);
        };
        if let Some(refused) = mutations.iter().find_map(Self::refusal) {
            return Err(refused);
        }
        let pins = mutations
            .iter()
            .map(|mutation| {
                let (key, value) = pin_for(mutation);
                (key.into_owned(), value)
            })
            .collect::<Vec<_>>();
        let _writer = self
            .writer
            .lock()
            .expect("Config document writer lock is not poisoned");
        write_pins(root, &pins)?;
        let changed = pins.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>();
        Ok(next_in_force(in_force, load(Some(root)), &changed))
    }
}

/// What the filesystem says of every name a Config Document may go by. Two that
/// differ say the documents may have changed; two that agree do not say they
/// have not, since an edit of the same length within one tick of a file's
/// modification time, or one that sets that time back, leaves a stamp as it was.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocumentStamps(Vec<DocumentStamp>);

impl DocumentStamps {
    /// Whether a document was modified within `recently` of `now`, which is
    /// too soon to trust a stamp: an edit still to come may fall in the same
    /// tick of its modification time. A time that cannot be told, or that
    /// stands ahead of `now`, counts as recent.
    pub fn modified_within(&self, recently: Duration, now: SystemTime) -> bool {
        self.0.iter().any(|stamp| match stamp {
            DocumentStamp::Absent => false,
            DocumentStamp::Untold(_) => true,
            DocumentStamp::Present { modified, .. } => modified.is_none_or(|modified| {
                now.duration_since(modified)
                    .map_or(true, |since| since < recently)
            }),
        })
    }
}

/// What the filesystem says of one name a Config Document may go by, following
/// symlinks, so a document a dotfile manager links here is judged by what the
/// link reaches.
#[derive(Clone, Debug, Eq, PartialEq)]
enum DocumentStamp {
    Absent,
    /// Whether it exists could not be told.
    Untold(std::io::ErrorKind),
    Present {
        modified: Option<SystemTime>,
        len: u64,
        /// Tells one file from another where a link is pointed elsewhere or a
        /// file renamed over this one, whose time and length may well match:
        /// a Nix store gives every file one modification time. Where no such
        /// number is to be had, only the next read regardless tells them apart.
        #[cfg(unix)]
        file: (u64, u64),
    },
}

impl DocumentStamp {
    fn of(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(metadata) => Self::Present {
                modified: metadata.modified().ok(),
                len: metadata.len(),
                #[cfg(unix)]
                file: {
                    use std::os::unix::fs::MetadataExt;
                    (metadata.dev(), metadata.ino())
                },
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::Absent,
            Err(error) => Self::Untold(error.kind()),
        }
    }
}

/// What is to be in force given `in_force` and `said`, the stack as just read:
/// what each Setting declaring [`OutsideEdit::Followed`] says, and `changed`, the
/// key this Server itself just edited, and `in_force` for the rest. Each other
/// key the stack says something else of gets a diagnostic, worked out afresh from
/// the two, so it stands as long as they differ and is gone once they do not. A
/// document that cannot be read whole says nothing of what it pins, so all of
/// `in_force` stands and only the trouble is told: a save half-done or an edit
/// mistyped takes nothing away from a running Server. Only a Server starting has
/// nothing else to go on, and so runs on the built-in defaults instead.
fn next_in_force(
    in_force: &SettingsSnapshot,
    said: SettingsSnapshot,
    changed: &[&str],
) -> SettingsSnapshot {
    if said
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.severity == SettingsDiagnosticSeverity::Error)
    {
        return SettingsSnapshot {
            diagnostics: said.diagnostics,
            ..in_force.clone()
        };
    }
    let mut next = SettingsSnapshot {
        diagnostics: said.diagnostics.clone(),
        ..in_force.clone()
    };
    for descriptor in SCHEMA {
        if descriptor.outside_edit() == OutsideEdit::Followed || changed.contains(&descriptor.key) {
            apply(
                descriptor,
                &mut next.settings,
                &descriptor.value(&said.settings),
            );
            match said.pinned.get(descriptor.key) {
                Some(document) => {
                    next.pinned
                        .insert(descriptor.key.to_owned(), document.clone());
                }
                None => {
                    next.pinned.remove(descriptor.key);
                }
            }
        } else if descriptor.value(&said.settings) != descriptor.value(&next.settings)
            && let Some(document) = said
                .pinned
                .get(descriptor.key)
                .or_else(|| in_force.pinned.get(descriptor.key))
        {
            next.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::AtNextStart,
                file: document.clone(),
                key: Some(descriptor.key.to_owned()),
                message: AT_NEXT_START.to_owned(),
            });
        }
    }
    acp_providers::next_in_force(in_force, &said, changed, &mut next);
    next
}

/// What a diagnostic says of a key a Config Document says something else of
/// than what is in force, which never names either value.
const AT_NEXT_START: &str =
    "says something other than the value in force, and takes effect at the next start";

/// Why a typed mutation could not reach the Config Document.
#[derive(Debug)]
pub enum SettingsMutationError {
    /// No config root resolved, so there is nowhere to pin a Setting.
    NoConfigRoot,
    /// The document on disk cannot take a surgical edit: it does not parse, or
    /// something that is not an object stands where a Setting's group belongs.
    /// Shaman never rewrites a document to fix it.
    NotEditable { path: PathBuf, reason: String },
    /// The filesystem refused the read or the write the edit needed.
    Io { path: PathBuf, message: String },
    /// The change pins what the loader would not read back: an ACP
    /// Provider's Setting for an ID no ACP Provider may take, or a value it
    /// does not accept. `reason` follows "because" and names no value.
    Refused { key: String, reason: String },
    /// The change would take away a Provider while a Session on it is
    /// Working, which it waits for rather than cut that Turn short.
    ProviderWorking { provider: ProviderId },
}

impl fmt::Display for SettingsMutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoConfigRoot => write!(
                formatter,
                "no config root is configured, so there is nowhere to pin a setting"
            ),
            Self::NotEditable { path, reason } => {
                write!(formatter, "Config document {path:?} {reason}")
            }
            Self::Io { path, message } => {
                write!(formatter, "Config document {path:?} {message}")
            }
            Self::Refused { key, reason } => {
                write!(formatter, "{key} was not changed, because {reason}")
            }
            Self::ProviderWorking { provider } => write!(
                formatter,
                "provider {provider} was not removed, because a session on it is working; \
                 try again once it settles"
            ),
        }
    }
}

impl std::error::Error for SettingsMutationError {}

/// The Setting a mutation targets, spelled as its dotted key, and the JSON
/// that pins it — `None` to remove the pin.
fn pin_for(mutation: &SettingMutation) -> (Cow<'static, str>, Option<Value>) {
    fn pinned<T: serde::Serialize>(value: &Option<T>) -> Option<Value> {
        value
            .as_ref()
            .map(|value| serde_json::to_value(value).expect("Setting values always serialize"))
    }
    let (key, value) = match mutation {
        SettingMutation::ProviderAcp { provider, pin } => {
            return (Cow::Owned(pin.setting().key(provider)), pinned_value(pin));
        }
        SettingMutation::TextSelectionCopy { value } => (TEXT_SELECTION_COPY, pinned(value)),
        SettingMutation::TextSelectionPlainText { value } => {
            (TEXT_SELECTION_PLAIN_TEXT, pinned(value))
        }
        SettingMutation::ComposerCollapsePastes { value } => {
            (COMPOSER_COLLAPSE_PASTES, pinned(value))
        }
        SettingMutation::AppearanceTheme { value } => (APPEARANCE_THEME, pinned(value)),
        SettingMutation::AppearanceMode { value } => (APPEARANCE_MODE, pinned(value)),
        SettingMutation::AppearanceLandingPage { value } => {
            (APPEARANCE_LANDING_PAGE, pinned(value))
        }
        SettingMutation::AppearanceShowIcons { value } => (APPEARANCE_SHOW_ICONS, pinned(value)),
        SettingMutation::TranscriptDefaultFoldPosture { value } => {
            (TRANSCRIPT_DEFAULT_FOLD_POSTURE, pinned(value))
        }
        SettingMutation::TranscriptGroups { value } => (TRANSCRIPT_GROUPS, pinned(value)),
        SettingMutation::TranscriptReasoningVisibility { value } => {
            (TRANSCRIPT_REASONING_VISIBILITY, pinned(value))
        }
        SettingMutation::TranscriptToolCallVisibility { value } => {
            (TRANSCRIPT_TOOL_CALL_VISIBILITY, pinned(value))
        }
        SettingMutation::TranscriptCommandAutoExpand { value } => {
            (TRANSCRIPT_COMMAND_AUTO_EXPAND, pinned(value))
        }
        SettingMutation::TranscriptImagePreviews { value } => {
            (TRANSCRIPT_IMAGE_PREVIEWS, pinned(value))
        }
        SettingMutation::TranscriptCompactProgress { value } => {
            (TRANSCRIPT_COMPACT_PROGRESS, pinned(value))
        }
        SettingMutation::SessionContentWidth { value } => (SESSION_CONTENT_WIDTH, pinned(value)),
        SettingMutation::DerivationErrand { value } => (DERIVATION_ERRAND, pinned(value)),
        SettingMutation::SidebarInitialVisibility { value } => {
            (SIDEBAR_INITIAL_VISIBILITY, pinned(value))
        }
        SettingMutation::SidebarInitialWidth { value } => (SIDEBAR_INITIAL_WIDTH, pinned(value)),
        SettingMutation::SidebarInitialScope { value } => (SIDEBAR_INITIAL_SCOPE, pinned(value)),
        SettingMutation::SidebarAutoSettle { value } => (SIDEBAR_AUTO_SETTLE, pinned(value)),
        SettingMutation::SidebarRowDensity { value } => (SIDEBAR_ROW_DENSITY, pinned(value)),
        SettingMutation::AsideInitialVisibility { value } => {
            (ASIDE_INITIAL_VISIBILITY, pinned(value))
        }
        SettingMutation::AsideInitialWidth { value } => (ASIDE_INITIAL_WIDTH, pinned(value)),
        SettingMutation::NotificationsEvents { value } => (NOTIFICATIONS_EVENTS, pinned(value)),
        SettingMutation::WorktreeAutoReclaim { value } => (WORKTREE_AUTO_RECLAIM, pinned(value)),
        SettingMutation::WorktreeAfterCreation { value } => {
            (WORKTREE_AFTER_CREATION, pinned(value))
        }
        SettingMutation::WorktreeNewForIssues { value } => (WORKTREE_NEW_FOR_ISSUES, pinned(value)),
        SettingMutation::SourceControlWritingStyle { value } => {
            (SOURCE_CONTROL_WRITING_STYLE, pinned(value))
        }
        SettingMutation::SourceControlWritingStyleInstructions { value } => {
            (SOURCE_CONTROL_WRITING_STYLE_INSTRUCTIONS, pinned(value))
        }
        SettingMutation::WorkspaceRoots { value } => (WORKSPACE_ROOTS, pinned(value)),
        SettingMutation::ProviderCodexEnabled { value } => (PROVIDER_CODEX_ENABLED, pinned(value)),
        SettingMutation::ProviderCodexReasoningSummary { value } => {
            (PROVIDER_CODEX_REASONING_SUMMARY, pinned(value))
        }
        SettingMutation::ProviderCodexApprovalPolicy { value } => {
            (PROVIDER_CODEX_APPROVAL_POLICY, pinned(value))
        }
        SettingMutation::ProviderCodexSandboxMode { value } => {
            (PROVIDER_CODEX_SANDBOX_MODE, pinned(value))
        }
        SettingMutation::ProviderCopilotEnabled { value } => {
            (PROVIDER_COPILOT_ENABLED, pinned(value))
        }
        SettingMutation::ProviderCopilotPermissions { value } => {
            (PROVIDER_COPILOT_PERMISSIONS, pinned(value))
        }
        SettingMutation::ProviderCopilotFusionTiers { value } => {
            (PROVIDER_COPILOT_FUSION_TIERS, pinned(value))
        }
        SettingMutation::ProviderClaudeEnabled { value } => {
            (PROVIDER_CLAUDE_ENABLED, pinned(value))
        }
        SettingMutation::ProviderClaudePermissionMode { value } => {
            (PROVIDER_CLAUDE_PERMISSION_MODE, pinned(value))
        }
        SettingMutation::ServingEnabled { value } => (SERVING_ENABLED, pinned(value)),
        SettingMutation::ServingListener { value } => (SERVING_LISTENER, pinned(value)),
        SettingMutation::ServingPort { value } => (SERVING_PORT, pinned(value)),
        SettingMutation::ServingUdpPort { value } => (SERVING_UDP_PORT, pinned(value)),
        SettingMutation::ServingBindAddress { value } => (SERVING_BIND_ADDRESS, pinned(value)),
        SettingMutation::ServingRelays { value } => (SERVING_RELAYS, pinned(value)),
        SettingMutation::ServingHostnames { value } => (SERVING_HOSTNAMES, pinned(value)),
        SettingMutation::ServingDiscovery { value } => (SERVING_DISCOVERY, pinned(value)),
        SettingMutation::NetworkMapTailscale { value } => (NETWORK_MAP_TAILSCALE, pinned(value)),
        SettingMutation::ForgeHosts { value } => (FORGE_HOSTS, pinned(value)),
        SettingMutation::ServerDescription { value } => (SERVER_DESCRIPTION, pinned(value)),
        SettingMutation::BrokerEnabled { value } => (BROKER_ENABLED, pinned(value)),
        SettingMutation::BrokerCrossWorkspaceSubagents { value } => {
            (BROKER_CROSS_WORKSPACE_SUBAGENTS, pinned(value))
        }
        SettingMutation::BrokerForgeWrites { value } => (BROKER_FORGE_WRITES, pinned(value)),
        SettingMutation::BrokerMaxDepth { value } => (BROKER_MAX_DEPTH, pinned(value)),
        SettingMutation::BrokerSubagentInactivityTimeout { value } => {
            (BROKER_SUBAGENT_INACTIVITY_TIMEOUT, pinned(value))
        }
        SettingMutation::BrokerMaxConcurrentSubagents { value } => {
            (BROKER_MAX_CONCURRENT_SUBAGENTS, pinned(value))
        }
        SettingMutation::CompactionScheduledEnabled { value } => {
            (COMPACTION_SCHEDULED_ENABLED, pinned(value))
        }
        SettingMutation::CompactionScheduledMinimumPenalty { value } => {
            (COMPACTION_SCHEDULED_MINIMUM_PENALTY, pinned(value))
        }
        SettingMutation::CompactionScheduledSessions { value } => {
            (COMPACTION_SCHEDULED_SESSIONS, pinned(value))
        }
        SettingMutation::UpdatesMode { value } => (UPDATES_MODE, pinned(value)),
        SettingMutation::InteractivePairing { value } => (INTERACTIVE_PAIRING, pinned(value)),
        SettingMutation::VisualsPreviewBrowser { value } => {
            (VISUALS_PREVIEW_BROWSER, pinned(value))
        }
        SettingMutation::VisualsDisplay { value } => (VISUALS_DISPLAY, pinned(value)),
    };
    (Cow::Borrowed(key), value)
}

/// The JSON `pin` writes into a Config Document, `None` where it takes a pin
/// out: its value, as it crosses the wire.
fn pinned_value(pin: &AcpProviderPin) -> Option<Value> {
    match serde_json::to_value(pin).expect("a pin always serializes") {
        Value::Object(mut pin) => pin.remove("value").filter(|value| !value.is_null()),
        _ => unreachable!("a pin serializes as its name and value"),
    }
}

/// Reads the winning Config Document, edits it, and writes it back. Parsing,
/// editing, and serializing happen in this one scope because CST handles are
/// not `Send`; an edit that changes nothing writes nothing.
fn write_pins(
    config_dir: &Path,
    pins: &[(String, Option<Value>)],
) -> Result<(), SettingsMutationError> {
    // The document a pin lands in is the one the loader reads back: the
    // highest-precedence document of the stack, or the primary name when the
    // user has no Config Document yet. Where which one that is cannot be
    // told, nothing is written.
    let mut discovered = Vec::new();
    let mut documents = discover_documents(config_dir, &mut discovered);
    if let Some(untold) = discovered
        .into_iter()
        .find(|diagnostic| diagnostic.severity == SettingsDiagnosticSeverity::Error)
    {
        return Err(SettingsMutationError::Io {
            path: untold.file,
            message: untold.message,
        });
    }
    let path = documents
        .pop()
        .unwrap_or_else(|| config_dir.join(PRIMARY_CONFIG_FILE));
    let existing = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(SettingsMutationError::Io {
                path,
                message: format!("could not be read: {error}"),
            });
        }
    };
    // A document that does not exist yet is edited as if it were an empty
    // object, so the first pin has somewhere to land. An edit that leaves that
    // object as empty as it found it — an unset of something never pinned —
    // writes nothing, so a reset on a fresh install creates no file.
    let before = existing.as_deref().unwrap_or(EMPTY_DOCUMENT);
    let mut edited = before.to_owned();
    for (key, value) in pins {
        edited = edited_document(&edited, &path, key, value.as_ref())?;
    }
    if edited == before {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| SettingsMutationError::Io {
            path: path.clone(),
            message: format!("could not be created: its directory does not exist ({error})"),
        })?;
    }
    fs::write(&path, edited).map_err(|error| SettingsMutationError::Io {
        path,
        message: format!("could not be written: {error}"),
    })
}

/// The document's text after the edit: the pin written where the schema's key
/// path says it belongs, or removed from there, with every other byte of the
/// document left as its author wrote it.
fn edited_document(
    text: &str,
    path: &Path,
    key: &str,
    value: Option<&Value>,
) -> Result<String, SettingsMutationError> {
    let not_editable = |reason: &str| SettingsMutationError::NotEditable {
        path: path.to_path_buf(),
        reason: reason.to_owned(),
    };
    let document = CstRootNode::parse(text, &parse_options())
        .map_err(|error| not_editable(&format!("is not valid JSONC: {error}")))?;
    let mut object = match document.object_value() {
        Some(object) => object,
        // A document holding nothing but comments still has room for a pin.
        None if document.value().is_none() => document.object_value_or_set(),
        None => return Err(not_editable("does not hold an object at its top level")),
    };
    let mut names = key.split('.').collect::<Vec<_>>();
    let name = names.pop().expect("every schema key names a setting");
    // Each group on the way in, with the object holding it, so an unset can
    // take the groups that existed only for the pin it removes.
    let mut groups: Vec<(CstObject, &str, CstObject)> = Vec::new();
    for group in names {
        let holder = object.clone();
        object = match value {
            Some(_) => holder.object_value_or_create(group).ok_or_else(|| {
                not_editable(&format!(
                    "holds something other than an object at {group:?}, where this setting belongs"
                ))
            })?,
            // Nothing to unset below a group the document never wrote.
            None => match holder.object_value(group) {
                Some(group) => group,
                None => return Ok(text.to_owned()),
            },
        };
        groups.push((holder, group, object.clone()));
    }
    match value {
        Some(value) => write_property(&object, name, value),
        None => {
            let Some(property) = object.get(name) else {
                return Ok(text.to_owned());
            };
            property.remove();
            // A group that held only the removed pin goes with it, so the
            // document stays as sparse as the user's own hand would keep it. A
            // group still holding a comment stays: that comment is the
            // author's to remove, not Shaman's.
            for (holder, group_name, group) in groups.into_iter().rev() {
                let is_spent = group.properties().is_empty()
                    && !group.children().iter().any(CstNode::is_comment);
                if !is_spent {
                    break;
                }
                if let Some(property) = holder.get(group_name) {
                    property.remove();
                }
            }
        }
    }
    Ok(document.to_string())
}

/// Writes `value` as the property `name` of `object`. An object written over
/// an object is written member by member, so whatever the author wrote
/// within it that the value keeps — a comment beside an `env` variable, say —
/// stays as they wrote it.
fn write_property(object: &CstObject, name: &str, value: &Value) {
    let Some(property) = object.get(name) else {
        object.append(name, input_value(value));
        return;
    };
    match (value, property.object_value()) {
        (Value::Object(members), Some(written)) => write_members(&written, members),
        // A member already holding the value is left as its author wrote
        // it, comments and layout and all, so a change beside it touches
        // nothing of it.
        _ if written_value(&property) == Some(value.clone()) => {}
        _ => property.set_value(input_value(value)),
    }
}

/// The value `property` holds, read as the loader reads a document.
fn written_value(property: &CstObjectProp) -> Option<Value> {
    jsonc_parser::parse_to_serde_value(&property.value()?.to_string(), &parse_options())
        .ok()
        .flatten()
}

/// Makes `object` hold `members` and nothing else, as [`write_property`]
/// writes each.
fn write_members(object: &CstObject, members: &Map<String, Value>) {
    for property in object.properties() {
        if property
            .name()
            .and_then(|name| name.decoded_value().ok())
            .is_none_or(|name| !members.contains_key(&name))
        {
            property.remove();
        }
    }
    for (name, value) in members {
        write_property(object, name, value);
    }
}

fn input_value(value: &Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(value) => CstInputValue::Bool(*value),
        Value::Number(value) => CstInputValue::Number(value.to_string()),
        Value::String(value) => CstInputValue::String(value.clone()),
        Value::Array(items) => CstInputValue::Array(items.iter().map(input_value).collect()),
        Value::Object(entries) => CstInputValue::Object(
            entries
                .iter()
                .map(|(name, value)| (name.clone(), input_value(value)))
                .collect(),
        ),
    }
}

/// JSONC per the spec: comments and trailing commas, nothing looser. The
/// loader and the editor read every document the same way.
fn parse_options() -> ParseOptions {
    ParseOptions {
        allow_comments: true,
        allow_trailing_commas: true,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
    }
}

/// The Workspace Roots `snapshot` holds, where they are the user's word in
/// full: no Config Document was ignored, nor anything of the `workspace`
/// group — the group itself, the Roots, any entry of them, or a key beside
/// them that may be the Roots misspelled. A document that could not be read,
/// parsed or taken whole there leaves Roots that name nothing the user said,
/// so nothing may be taken away on their account.
pub(crate) fn workspace_roots_named_whole(snapshot: &SettingsSnapshot) -> Option<&[String]> {
    const GROUP: &str = "workspace";
    let touches_the_roots = |key: &str| {
        key == GROUP
            || key
                .strip_prefix(GROUP)
                .is_some_and(|rest| rest.starts_with('.'))
    };
    debug_assert!(touches_the_roots(WORKSPACE_ROOTS));
    snapshot
        .diagnostics
        .iter()
        .all(|diagnostic| {
            // A document merely ahead of what is in force ignored nothing:
            // the Roots in force are as much the user's word as they were.
            diagnostic.severity == SettingsDiagnosticSeverity::AtNextStart
                || (diagnostic.severity != SettingsDiagnosticSeverity::Error
                    && !diagnostic.key.as_deref().is_some_and(touches_the_roots))
        })
        .then_some(snapshot.settings.workspace.roots.as_slice())
}

/// The Relays `snapshot` pins, and the Config Document pinning them.
pub(crate) fn relay_pins(snapshot: &SettingsSnapshot) -> (&[String], Option<&Path>) {
    (
        &snapshot.settings.serving.relays,
        snapshot.pinned.get(SERVING_RELAYS).map(PathBuf::as_path),
    )
}

/// Loads the Config Document stack under `config_dir` and collapses it into
/// the effective-settings snapshot. `None` — no configured root — loads pure
/// defaults, which is also what any broken document degrades to.
fn load(config_dir: Option<&Path>) -> SettingsSnapshot {
    let mut snapshot = SettingsSnapshot::default();
    let Some(config_dir) = config_dir else {
        return snapshot;
    };
    for document in discover_documents(config_dir, &mut snapshot.diagnostics) {
        apply_document(&document, &mut snapshot);
    }
    snapshot
}

/// Emits every diagnostic to the Log at the severity it carries.
pub fn log_diagnostics(diagnostics: &[SettingsDiagnostic]) {
    for diagnostic in diagnostics {
        match diagnostic.severity {
            SettingsDiagnosticSeverity::Error => tracing::error!(
                file = %diagnostic.file.display(),
                key = diagnostic.key.as_deref(),
                "configuration problem: {}",
                diagnostic.message
            ),
            SettingsDiagnosticSeverity::Warning => tracing::warn!(
                file = %diagnostic.file.display(),
                key = diagnostic.key.as_deref(),
                "configuration problem: {}",
                diagnostic.message
            ),
            SettingsDiagnosticSeverity::AtNextStart => tracing::info!(
                file = %diagnostic.file.display(),
                key = diagnostic.key.as_deref(),
                "Config document {}",
                diagnostic.message
            ),
        }
    }
}

/// The ordered Config Document stack under one root, lowest precedence first.
/// Depth one today: `shaman.jsonc`, or `shaman.json` when it is the only file,
/// with a diagnostic when both exist and the fallback is ignored.
fn discover_documents(
    config_dir: &Path,
    diagnostics: &mut Vec<SettingsDiagnostic>,
) -> Vec<PathBuf> {
    discover_documents_by(config_dir, diagnostics, |path| match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    })
}

/// [`discover_documents`], each name told present or absent by `is_file`.
/// A name that cannot be told either way — its directory cannot be
/// searched, say — is an error of the stack as a whole rather than an
/// absent document: which document wins cannot be known, so none is read,
/// and the error says why, as a document that could not be read does.
fn discover_documents_by(
    config_dir: &Path,
    diagnostics: &mut Vec<SettingsDiagnostic>,
    is_file: impl Fn(&Path) -> std::io::Result<bool>,
) -> Vec<PathBuf> {
    let primary = config_dir.join(PRIMARY_CONFIG_FILE);
    let fallback = config_dir.join(FALLBACK_CONFIG_FILE);
    let mut untold = false;
    let mut present = |path: &Path| {
        is_file(path).unwrap_or_else(|error| {
            untold = true;
            diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Error,
                file: path.to_path_buf(),
                key: None,
                message: format!(
                    "ignored, with every config document beside it, because whether it exists \
                     could not be told: {error}"
                ),
            });
            false
        })
    };
    let found = (present(&primary), present(&fallback));
    if untold {
        return Vec::new();
    }
    match found {
        (true, true) => {
            diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Warning,
                file: fallback,
                key: None,
                message: format!("ignored because {PRIMARY_CONFIG_FILE} exists and wins"),
            });
            vec![primary]
        }
        (true, false) => vec![primary],
        (false, true) => vec![fallback],
        (false, false) => Vec::new(),
    }
}

fn apply_document(path: &Path, snapshot: &mut SettingsSnapshot) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Error,
                file: path.to_path_buf(),
                key: None,
                message: format!("ignored because it could not be read: {error}"),
            });
            return;
        }
    };
    let root = match jsonc_parser::parse_to_serde_value(&text, &parse_options()) {
        Ok(root) => root,
        Err(error) => {
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Error,
                file: path.to_path_buf(),
                key: None,
                message: format!("ignored because it is not valid JSONC: {error}"),
            });
            return;
        }
    };
    match root {
        None | Some(Value::Null) => {}
        Some(Value::Object(entries)) => {
            for (name, value) in &entries {
                apply_key(path, "", name, value, snapshot);
            }
        }
        Some(_) => {
            snapshot.diagnostics.push(SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Error,
                file: path.to_path_buf(),
                key: None,
                message: "ignored because its top level is not an object".to_owned(),
            });
        }
    }
}

fn apply_key(
    path: &Path,
    prefix: &str,
    name: &str,
    value: &Value,
    snapshot: &mut SettingsSnapshot,
) {
    let key = if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}.{name}")
    };
    // A property name containing a dot would collide with the nested spelling
    // the schema defines; admitting it as a second spelling would leave pins
    // the future format-preserving editor cannot target.
    if name.contains('.') {
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::Warning,
            file: path.to_path_buf(),
            key: Some(key),
            message: "ignored because settings nest as objects, not dotted names".to_owned(),
        });
        return;
    }
    // Beneath `provider`, an ID no Native Provider has is an ACP Provider's,
    // whatever it is, so the entry is told of as one; and a Native Provider's
    // ID is reserved to it, so an ACP Provider defined under one is refused.
    if prefix == PROVIDER && !NATIVE_PROVIDER_IDS.contains(&name) {
        acp_providers::apply_entry(path, name, value, snapshot);
        return;
    }
    if acp_providers::is_reserved_definition(&key) {
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::Warning,
            file: path.to_path_buf(),
            key: Some(key),
            message: acp_providers::RESERVED_DEFINITION.to_owned(),
        });
        return;
    }
    if let Some(descriptor) = SCHEMA.iter().find(|descriptor| descriptor.key == key) {
        let (pins, ignored) = match apply(descriptor, &mut snapshot.settings, value) {
            Applied::Whole => (true, Vec::new()),
            // A list holding an entry the Setting does not take still pins
            // the rest of it, each entry ignored alone named by its own
            // diagnostic.
            Applied::Partly(ignored) => (true, ignored),
            Applied::Refused => (
                false,
                vec![format!(
                    "ignored because its value is not {}",
                    descriptor.expected()
                )],
            ),
        };
        if pins {
            snapshot.pinned.insert(key.clone(), path.to_path_buf());
        }
        snapshot
            .diagnostics
            .extend(ignored.into_iter().map(|message| SettingsDiagnostic {
                severity: SettingsDiagnosticSeverity::Warning,
                file: path.to_path_buf(),
                key: Some(key.clone()),
                message,
            }));
        return;
    }
    let is_group = SCHEMA
        .iter()
        .any(|descriptor| descriptor.key.starts_with(&format!("{key}.")));
    if !is_group {
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::Warning,
            file: path.to_path_buf(),
            key: Some(key),
            message: "ignored because it is not a known setting".to_owned(),
        });
        return;
    }
    match value {
        Value::Object(entries) => {
            for (name, value) in entries {
                apply_key(path, &key, name, value, snapshot);
            }
        }
        _ => snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::Warning,
            file: path.to_path_buf(),
            key: Some(key),
            message: "ignored because it should be an object of settings".to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use crate::protocol::{
        ClientKind, CommandAutoExpand, FoldPosture, SessionContentWidth, SettingScope,
        TranscriptSettings,
        settings::{RefusedEntry, SettingChoiceSurface, SettingValues},
    };
    use serde_json::json;

    /// A Config Document is written by hand, so a key it holds that a
    /// Setting does not take is a mistake to tell of, never a field from a
    /// newer side to pass over as the wire does (ADR-0078): a pinned Agent
    /// Selection is the one Setting whose value is an object of fields.
    #[test]
    fn a_pinned_agent_selection_takes_no_field_it_does_not_know_though_the_wire_does() {
        let descriptor = SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == DERIVATION_ERRAND)
            .expect("derivation is a Setting");
        let mut settings = EffectiveSettings::default();
        assert_eq!(
            apply(
                descriptor,
                &mut settings,
                &serde_json::json!({
                    "provider": "codex",
                    "model": "gpt-5-mini",
                    "options": [{
                        "id": "reasoning_effort",
                        "value": { "type": "select", "choice": "high" },
                    }],
                }),
            ),
            Applied::Whole
        );

        for misspelt in [
            serde_json::json!({ "provider": "codex", "model": "gpt-5-mini", "options": [], "effort": "high" }),
            serde_json::json!({
                "provider": "codex",
                "model": "gpt-5-mini",
                "options": [{
                    "id": "reasoning_effort",
                    "value": { "type": "select", "choice": "high" },
                    "label": "Reasoning",
                }],
            }),
            serde_json::json!({
                "provider": "codex",
                "model": "gpt-5-mini",
                "options": [{
                    "id": "reasoning_effort",
                    "value": { "type": "select", "choice": "high", "default": "low" },
                }],
            }),
        ] {
            let mut settings = EffectiveSettings::default();
            assert_eq!(
                apply(descriptor, &mut settings, &misspelt),
                Applied::Refused,
                "{misspelt} holds a key no Agent Selection takes"
            );
            assert_eq!(settings.derivation.errand, DerivationErrand::default());
            assert!(
                matches!(
                    serde_json::from_value::<DerivationErrand>(misspelt),
                    Ok(DerivationErrand::Pinned(_))
                ),
                "the same value on the wire is read past what it adds"
            );
        }
    }

    /// A Provider's own approval Setting a document spells otherwise than any
    /// value it takes is refused, even though the wire reads the same
    /// spelling as a kind this build does not know.
    #[test]
    fn a_provider_approval_setting_a_document_misspells_is_refused() {
        for key in [
            PROVIDER_CODEX_APPROVAL_POLICY,
            PROVIDER_CODEX_SANDBOX_MODE,
            PROVIDER_COPILOT_PERMISSIONS,
            PROVIDER_CLAUDE_PERMISSION_MODE,
        ] {
            let descriptor = SCHEMA
                .iter()
                .find(|descriptor| descriptor.key == key)
                .expect("the Setting is in the schema");
            let mut settings = EffectiveSettings::default();
            for misspelt in ["sometimes", "unknown"] {
                assert_eq!(
                    apply(descriptor, &mut settings, &serde_json::json!(misspelt)),
                    Applied::Refused,
                    "{key} = {misspelt:?}"
                );
            }
            assert_eq!(settings, EffectiveSettings::default(), "{key}");
        }
    }

    /// No Setting of the schema resets through an ACP Provider's pin, which
    /// is what lets `server_declaration` leave that pin to `acp_providers`.
    #[test]
    fn no_setting_of_the_schema_resets_through_an_acp_providers_pin() {
        for descriptor in SCHEMA {
            assert!(
                !matches!(descriptor.reset, SettingMutation::ProviderAcp { .. }),
                "{}",
                descriptor.key
            );
        }
    }

    /// A Config Document name that cannot be told present or absent — its
    /// directory cannot be searched, say — is an error of the whole stack,
    /// so no document is read and the Roots it leaves are no word of the
    /// user's; one that is simply not there is no error at all.
    #[test]
    fn a_document_name_that_cannot_be_told_present_or_absent_is_an_error_of_the_stack() {
        let config_dir = Path::new("config");
        let mut diagnostics = Vec::new();
        let documents = discover_documents_by(config_dir, &mut diagnostics, |path| {
            if path.ends_with(PRIMARY_CONFIG_FILE) {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(true)
            }
        });

        assert_eq!(
            documents,
            Vec::<PathBuf>::new(),
            "which document wins cannot be told, so none is read"
        );
        let [diagnostic] = diagnostics.as_slice() else {
            panic!("one diagnostic says why: {diagnostics:?}");
        };
        assert_eq!(
            (
                diagnostic.severity,
                diagnostic.file.as_path(),
                diagnostic.key.as_deref()
            ),
            (
                SettingsDiagnosticSeverity::Error,
                config_dir.join(PRIMARY_CONFIG_FILE).as_path(),
                None
            )
        );
        let snapshot = SettingsSnapshot {
            diagnostics,
            ..SettingsSnapshot::default()
        };
        assert_eq!(workspace_roots_named_whole(&snapshot), None);

        let mut diagnostics = Vec::new();
        assert_eq!(
            discover_documents_by(config_dir, &mut diagnostics, |_| Ok(false)),
            Vec::<PathBuf>::new()
        );
        assert_eq!(diagnostics, [], "no document there is no error");
    }

    /// The JSON a pin writes into the Config Document, which is what the
    /// loader will read back and what a client shows.
    fn pinned_value(mutation: &SettingMutation) -> Value {
        serde_json::to_value(mutation).expect("Setting mutations always serialize")["value"].clone()
    }

    /// One Setting written twice, once in each shape, so that a guard reading
    /// both is reading the same Setting and never two that differ in some
    /// second way. It borrows the Fold posture Setting's key, typed field, and
    /// pins, so each stand-in pins, applies, and resets exactly as the shipped
    /// Setting does; only what it says it accepts differs.
    const fn posture_stand_in(values: SettingValues) -> SettingDescriptor {
        SettingDescriptor {
            key: TRANSCRIPT_DEFAULT_FOLD_POSTURE,
            label: "Default fold posture",
            description: "How a session view opens",
            group: SettingGroup::General,
            scope: SettingScope::EVERY_CLIENT,
            sidekick: SidekickAccess::ReadAndChange,
            values,
            reset: SettingMutation::TranscriptDefaultFoldPosture { value: None },
        }
    }

    /// The one posture both stand-ins name, leaving the other a value one of
    /// them must describe and the other cannot express at all.
    const FOLDED: &[SettingChoice] = &[SettingChoice {
        value: "folded",
        plain: None,
        needs_remote: false,
        build_mutation: || SettingMutation::TranscriptDefaultFoldPosture {
            value: Some(FoldPosture::Folded),
        },
    }];

    /// A Setting shaped the way a fixed choice list cannot express one: part of
    /// what it holds the schema can name, and the rest it can only describe. No
    /// shipped Setting is open yet — the first is the one this shape was added
    /// for — so the guards below run over this stand-in as well, and cover the
    /// shape rather than only the Settings that happen to ship today.
    static OPEN_STAND_IN: SettingDescriptor = posture_stand_in(SettingValues::Open {
        named: FOLDED,
        accepts: "a posture Shaman worked out for itself",
        spell: |settings| match settings.transcript.default_fold_posture {
            FoldPosture::Folded => "folded".to_owned(),
            FoldPosture::Expanded => "expanded".to_owned(),
        },
        // A posture Shaman worked out is nothing a reader picks, which is the
        // half of the Open shape the shipped Setting does not cover.
        chosen_at: None,
    });

    /// The same Setting written the only way the schema could write one before
    /// an Open Setting was possible: its choices are the whole of what it
    /// accepts, so a value outside them is one it can neither name nor spell.
    static FIXED_STAND_IN: SettingDescriptor = posture_stand_in(SettingValues::Fixed(FOLDED));

    /// Every Setting the generic guards run over: the schema itself, and the
    /// stand-in for the shape no shipped Setting has yet.
    fn every_setting() -> impl Iterator<Item = &'static SettingDescriptor> {
        SCHEMA.iter().chain(std::iter::once(&OPEN_STAND_IN))
    }

    /// A choice is shown as the Config Document spells it, with JSON's own
    /// quoting elided: a string choice is its contents, and any other JSON
    /// value — a boolean above all — is its literal spelling.
    #[test]
    fn every_choice_is_spelled_the_way_the_config_document_spells_it() {
        for descriptor in every_setting() {
            for choice in descriptor.values.named() {
                let spelled = match pinned_value(&choice.mutation()) {
                    Value::String(text) => text,
                    other => other.to_string(),
                };
                assert_eq!(
                    spelled, choice.value,
                    "{} offers {:?} but pins something else",
                    descriptor.key, choice.value
                );
            }
        }
    }

    #[test]
    fn every_choice_a_setting_offers_becomes_the_effective_value_it_names() {
        for descriptor in every_setting() {
            for choice in descriptor.values.named() {
                let mut settings = EffectiveSettings::default();
                assert!(
                    apply(descriptor, &mut settings, &pinned_value(&choice.mutation()))
                        == Applied::Whole,
                    "{} rejects its own choice {:?}",
                    descriptor.key,
                    choice.value
                );
                assert_eq!(
                    descriptor.effective(&settings).map(|choice| choice.value),
                    Some(choice.value),
                    "{} does not read back the choice it just took",
                    descriptor.key
                );
            }
        }
    }

    /// A built-in default is a value the Setting can say out loud: a named
    /// choice for a Fixed Setting, which has nothing else to hold, and either
    /// that or a spelling of its own for an Open one.
    #[test]
    fn every_setting_reads_a_value_for_its_built_in_default() {
        let defaults = EffectiveSettings::default();
        for descriptor in every_setting() {
            assert!(
                descriptor.spelling(&defaults).is_some(),
                "{} defaults to a value it can neither name nor spell",
                descriptor.key
            );
        }
    }

    #[test]
    fn cycling_a_setting_walks_its_choices_in_order_and_wraps_past_the_last() {
        for descriptor in every_setting() {
            let mut settings = EffectiveSettings::default();
            let mut walked = Vec::new();
            for _ in 0..descriptor.values.named().len() {
                let next = descriptor
                    .next_choice(&settings, true)
                    .expect("a setting always offers somewhere to step");
                assert!(
                    apply(descriptor, &mut settings, &pinned_value(&next.mutation()))
                        == Applied::Whole,
                    "{} rejects the choice it stepped to",
                    descriptor.key
                );
                walked.push(next.value);
            }
            let offered = descriptor
                .values
                .named()
                .iter()
                .map(|choice| choice.value)
                .collect::<Vec<_>>();
            assert_eq!(
                walked.len(),
                offered.len(),
                "{} does not return to where it started",
                descriptor.key
            );
            for value in &offered {
                assert!(
                    walked.contains(value),
                    "{} never steps onto {value:?}",
                    descriptor.key
                );
            }
        }
    }

    #[test]
    fn forge_hosts_naming_one_host_twice_keep_the_first_and_say_so() {
        let mut hosts = std::collections::BTreeMap::new();
        let applied = apply_forge_hosts(
            &serde_json::json!({
                "ghe.corp:443": { "enabled": false },
                "ghe.corp": { "preferredUser": "me" },
                "GHE.corp:08443": {},
                "https://evil.example": {},
            }),
            &mut hosts,
        );
        assert_eq!(
            hosts.keys().map(String::as_str).collect::<Vec<_>>(),
            ["ghe.corp", "ghe.corp:8443"]
        );
        assert!(!hosts["ghe.corp"].enabled);
        let Applied::Partly(ignored) = applied else {
            panic!("{applied:?}");
        };
        assert_eq!(ignored.len(), 2, "{ignored:?}");
        assert!(
            ignored[0].contains("\"ghe.corp\"")
                && ignored[0].contains("already names the host ghe.corp"),
            "{ignored:?}"
        );
    }

    #[test]
    fn a_rejected_value_is_diagnosed_with_the_values_the_setting_accepts() {
        let expected = SCHEMA
            .iter()
            .map(SettingDescriptor::expected)
            .collect::<Vec<_>>();
        assert_eq!(
            expected,
            vec![
                "one of \"system\" or a theme name".to_owned(),
                "one of \"system\", \"dark\", or \"light\"".to_owned(),
                "one of \"Minimal\" or \"Fancy\"".to_owned(),
                "one of false or true".to_owned(),
                "one of \"folded\" or \"expanded\"".to_owned(),
                "one of \"collapsed\", \"expanded\", or \"off\"".to_owned(),
                "one of \"hidden\" or \"shown\"".to_owned(),
                "one of \"shown\" or \"hidden\"".to_owned(),
                "one of false or a whole number of milliseconds".to_owned(),
                "one of true or false".to_owned(),
                "one of true or false".to_owned(),
                "one of \"interactive\", \"on_demand\", or \"static\"".to_owned(),
                "one of \"fill\" or an integer of at least 50".to_owned(),
                // A Setting the schema can only partly enumerate names what it
                // can and describes the rest, in the same breath.
                "one of \"session\", \"off\", or an agent selection".to_owned(),
                "one of \"shown\" or \"hidden\"".to_owned(),
                "an integer of at least 24".to_owned(),
                "one of \"all_workspaces\", \"this_machine\", or \"current_workspace\"".to_owned(),
                "one of \"detailed\", \"balanced\", or \"compact\"".to_owned(),
                "one of \"off\" or a whole number of days, at least 1".to_owned(),
                "one of \"shown\" or \"hidden\"".to_owned(),
                "an integer of at least 24".to_owned(),
                // A boolean Setting is diagnosed as accepting `true` or
                // `false`, unquoted, because that is what the reader must type.
                "one of \"release\" or \"manual\"".to_owned(),
                "one of \"visible\" or \"markdown\"".to_owned(),
                "one of true or false".to_owned(),
                "one of \"all\", \"attention\", or \"none\"".to_owned(),
                "one of \"off\" or a whole number of days, at least 1".to_owned(),
                "one of \"return\" or \"stay\"".to_owned(),
                "one of false or true".to_owned(),
                // A list names what each of its entries must be.
                "a list of absolute paths or paths beginning with ~".to_owned(),
                "one of \"repositoryConventions\", \"conventionalCommits\", or \"customInstructions\""
                    .to_owned(),
                "text of at most 2,000 characters".to_owned(),
                "one of true or false".to_owned(),
                "one of \"auto\", \"concise\", \"detailed\", or \"none\"".to_owned(),
                "one of \"untrusted\", \"on-request\", or \"never\"".to_owned(),
                "one of \"read-only\", \"workspace-write\", or \"danger-full-access\"".to_owned(),
                "one of true or false".to_owned(),
                "one of \"ask\", \"auto\", or \"allowAll\"".to_owned(),
                "one of true or false".to_owned(),
                "one of \"default\", \"acceptEdits\", \"dontAsk\", \"bypassPermissions\", or \"auto\"".to_owned(),
                // Broker on, and Subagents beyond their own Workspace.
                "one of true or false".to_owned(),
                "one of true or false".to_owned(),
                // A Broker cap names both ends of what it takes, the upper one
                // being the most the count it is kept in can hold.
                "one of \"full\", \"noMergeOrApprove\", or \"readOnly\"".to_owned(),
                "one of \"off\" or a positive whole number of seconds".to_owned(),
                "an integer from 1 to 4294967295".to_owned(),
                "an integer from 1 to 4294967295".to_owned(),
                "one of false or true".to_owned(),
                "one of true or false".to_owned(),
                "a port from 0 to 65535".to_owned(),
                "one of \"auto\" or a port from 1 to 65535".to_owned(),
                "one of \"127.0.0.1\", \"::1\", \"0.0.0.0\", \"::\", or an IP address".to_owned(),
                "a list of https:// addresses each naming a relay's host, or http:// ones on this \
                 machine's loopback"
                    .to_owned(),
                "up to 16 hostnames as HOST, HOST:PORT or HOST:PORT (udp PORT)".to_owned(),
                "one of true or false".to_owned(),
                "one of true or false".to_owned(),
                // An object-valued Setting says what each of its entries holds.
                "an object naming each host, with its enabled, preferredUser and sshAliases"
                    .to_owned(),
                "a short one-line description (at most 300 characters), or an empty string to clear".to_owned(),
                "one of false or true".to_owned(),
                "one of false or true".to_owned(),
                // An amount of money is described, since no word lists it.
                "a dollar amount from 0 to 1000000, to the cent".to_owned(),
                "one of \"active\" or \"all\"".to_owned(),
                "one of false or true".to_owned(),
                "one of \"auto\", \"check_only\", or \"off\"".to_owned(),
                "one of \"automatic\", \"manual\", or \"disabled\"".to_owned(),
            ]
        );
    }

    /// A Setting the schema cannot enumerate has no word to tell the reader to
    /// type for part of what it accepts, so the diagnostic names what kind of
    /// thing belongs there instead — beside every value it can still spell out.
    #[test]
    fn a_setting_the_schema_cannot_enumerate_is_diagnosed_with_what_it_accepts() {
        assert_eq!(
            OPEN_STAND_IN.expected(),
            "one of \"folded\" or a posture Shaman worked out for itself"
        );
    }

    #[test]
    fn command_auto_expansion_opens_at_five_hundred_milliseconds_and_pins_the_delay() {
        let descriptor = SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == TRANSCRIPT_COMMAND_AUTO_EXPAND)
            .expect("the command auto-expansion setting is defined");
        let Some(SettingChoiceSurface::Numeric(choice)) = descriptor.chosen_at() else {
            panic!("the auto-expansion delay is chosen at the numeric editor");
        };
        let mut settings = EffectiveSettings::default();

        assert_eq!(descriptor.spelling(&settings).as_deref(), Some("false"));
        assert_eq!(
            choice.seed(&settings),
            CommandAutoExpand::DEFAULT_MILLIS.to_string(),
            "enabling auto-expansion starts at the suggested 500ms delay"
        );

        let mutation = choice.accept("275").expect("a millisecond delay is valid");
        assert_eq!(
            apply(descriptor, &mut settings, &pinned_value(&mutation)),
            Applied::Whole
        );
        assert_eq!(
            settings.transcript.command_auto_expand,
            CommandAutoExpand::AfterMillis(275)
        );
        assert_eq!(descriptor.spelling(&settings).as_deref(), Some("275ms"));
    }

    /// The reading a surface draws a Setting by: a named choice while it is on
    /// one, and the Setting's own words for a value the schema never named.
    #[test]
    fn an_open_setting_spells_the_value_it_holds_even_where_it_names_none() {
        let mut settings = EffectiveSettings::default();
        assert_eq!(OPEN_STAND_IN.spelling(&settings).as_deref(), Some("folded"));

        settings.transcript.default_fold_posture = FoldPosture::Expanded;
        assert_eq!(
            OPEN_STAND_IN
                .effective(&settings)
                .map(|choice| choice.value),
            None,
            "a value the setting names no choice for is on no choice"
        );
        assert_eq!(
            OPEN_STAND_IN.spelling(&settings).as_deref(),
            Some("expanded"),
            "and the setting spells it for whatever is drawing it"
        );
        assert_eq!(
            OPEN_STAND_IN
                .next_choice(&settings, true)
                .map(|choice| choice.value),
            Some("folded"),
            "cycling off a value with no neighbours lands on the first named one"
        );
    }

    /// A Fixed Setting's choices are the whole of what it accepts, so a value
    /// outside them is a schema that fell behind its own types. It reads as
    /// nothing at all rather than as a value the Setting made up, which is what
    /// leaves a client free to say so.
    #[test]
    fn a_fixed_setting_spells_nothing_for_a_value_it_does_not_name() {
        let settings = EffectiveSettings {
            transcript: TranscriptSettings {
                default_fold_posture: FoldPosture::Expanded,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            FIXED_STAND_IN
                .effective(&settings)
                .map(|choice| choice.value),
            None
        );
        assert_eq!(FIXED_STAND_IN.spelling(&settings), None);
    }

    /// The Setting the Open shape was added for holds an Agent Selection the
    /// reader picks, which is the half of that shape the stand-in above cannot
    /// cover: the value has no word to cycle onto, so the Setting names the
    /// surface it is chosen at and the pin that choice becomes.
    #[test]
    fn a_pinned_agent_selection_reads_back_as_the_selection_the_reader_chose() {
        let descriptor = SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == DERIVATION_ERRAND)
            .expect("the title, icon, and branch derivation setting is defined");
        let chosen = AgentSelection {
            provider: crate::protocol::ProviderId::new("codex"),
            model: crate::protocol::ModelId::new("gpt-5-mini"),
            options: Vec::new(),
        };
        let Some(SettingChoiceSurface::AgentSelection { current, pin }) = descriptor.chosen_at()
        else {
            panic!("an agent selection is chosen at the model picker");
        };

        let mut settings = EffectiveSettings::default();
        assert_eq!(
            current(&settings),
            None,
            "a setting holding one of its named values opens the picker on nothing in particular"
        );
        assert_eq!(
            apply(
                descriptor,
                &mut settings,
                &pinned_value(&pin(chosen.clone()))
            ),
            Applied::Whole
        );

        assert_eq!(
            settings.derivation.errand,
            DerivationErrand::Pinned(chosen.clone()),
            "the pin puts the reader's own selection in force"
        );
        assert_eq!(
            current(&settings),
            Some(chosen.clone()),
            "and reopening the picker lands on the model they chose"
        );
        assert_eq!(
            descriptor.effective(&settings).map(|choice| choice.value),
            None,
            "a pinned selection is none of the values the schema names"
        );
        assert_eq!(
            descriptor.spelling(&settings).as_deref(),
            Some("codex · gpt-5-mini"),
            "so the setting spells it for whatever is drawing it"
        );
        assert_eq!(
            descriptor
                .next_choice(&settings, true)
                .map(|choice| choice.value),
            Some("session"),
            "and cycling off it returns to the first value the schema names"
        );
    }

    /// Half of the guard that a Provider cannot ship without a working
    /// Enablement: every `provider.<id>.enabled` entry must actually reach the
    /// gate that reads it. The other half — that every built-in Provider has
    /// such an entry at all — lives beside the hosted Provider list in
    /// `server`, because that is the list which grows.
    #[test]
    fn every_provider_enablement_setting_reaches_the_gate_that_reads_it() {
        let mut checked = 0;
        for descriptor in SCHEMA {
            let Some(provider) = descriptor
                .key
                .strip_prefix("provider.")
                .and_then(|rest| rest.strip_suffix(".enabled"))
                .map(crate::protocol::ProviderId::new)
            else {
                continue;
            };
            let mut settings = EffectiveSettings::default();
            assert!(
                !settings.provider_enabled(&provider, crate::protocol::ProviderSource::Native),
                "{} must leave its provider off until the user enables it",
                descriptor.key
            );
            assert_eq!(
                apply(descriptor, &mut settings, &Value::Bool(true)),
                Applied::Whole,
                "{} must accept a JSON boolean",
                descriptor.key
            );
            assert!(
                settings.provider_enabled(&provider, crate::protocol::ProviderSource::Native),
                "{} does not reach the gate that reads provider `{provider}`'s enablement",
                descriptor.key
            );
            assert_eq!(
                apply(descriptor, &mut settings, &Value::Bool(false)),
                Applied::Whole,
                "{} must accept a JSON boolean",
                descriptor.key
            );
            assert!(
                !settings.provider_enabled(&provider, crate::protocol::ProviderSource::Native),
                "{} does not reach the gate that reads provider `{provider}`'s enablement",
                descriptor.key
            );
            checked += 1;
        }
        assert!(checked > 0, "no provider enablement setting is defined");
    }

    /// The Setting the schema keys `key`.
    fn setting(key: &str) -> &'static SettingDescriptor {
        SCHEMA
            .iter()
            .find(|descriptor| descriptor.key == key)
            .unwrap_or_else(|| panic!("{key} is a setting"))
    }

    /// A value in force reads as the pin that would hold it — the JSON a
    /// Config Document spells it with — and that JSON pins it back: for the
    /// built-in default and for every value the Setting names, so a Sidekick
    /// can always type back what it was told a Setting holds.
    #[test]
    fn every_value_in_force_reads_as_its_pin_and_pins_back_to_itself() {
        let defaults = EffectiveSettings::default();
        for descriptor in every_setting() {
            let value = descriptor.value(&defaults);
            let pin = descriptor
                .pin(&value)
                .unwrap_or_else(|| panic!("{} refuses its own default {value}", descriptor.key));
            assert_eq!(
                pin_for(&pin),
                (Cow::Borrowed(descriptor.key), Some(value.clone())),
                "{} pins its default as it reads",
                descriptor.key
            );
            for choice in descriptor.values.named() {
                assert_eq!(
                    descriptor.pin(&pinned_json(choice)).as_ref(),
                    Some(&choice.mutation()),
                    "{} pins {:?} as the choice does",
                    descriptor.key,
                    choice.value
                );
                let mut settings = defaults.clone();
                assert_eq!(
                    apply(descriptor, &mut settings, &pinned_json(choice)),
                    Applied::Whole
                );
                assert_eq!(
                    descriptor.value(&settings),
                    pinned_json(choice),
                    "{} reads {:?} back as it pins it",
                    descriptor.key,
                    choice.value
                );
            }
        }
    }

    /// A value a Setting names no choice for pins just as one it names does,
    /// where the Setting accepts it, and a value it does not accept pins
    /// nothing, judged as the loader judges one a Config Document pins.
    #[test]
    fn a_value_pins_only_where_the_setting_accepts_it() {
        assert_eq!(
            setting(SESSION_CONTENT_WIDTH).pin(&serde_json::json!(120)),
            Some(SettingMutation::SessionContentWidth {
                value: Some(SessionContentWidth::Maximum(120)),
            })
        );
        assert_eq!(
            setting(APPEARANCE_THEME).pin(&serde_json::json!("tokyonight")),
            Some(SettingMutation::AppearanceTheme {
                value: Some("tokyonight".to_owned()),
            })
        );
        let selection = AgentSelection {
            provider: ProviderId::new("codex"),
            model: crate::protocol::ModelId::new("gpt-5-mini"),
            options: Vec::new(),
        };
        let errand = setting(DERIVATION_ERRAND);
        let pinned = errand
            .pin(&serde_json::to_value(&selection).expect("a selection serializes"))
            .expect("an agent selection is a derivation errand's");
        assert_eq!(
            pinned,
            SettingMutation::DerivationErrand {
                value: Some(DerivationErrand::Pinned(selection)),
            }
        );
        for (key, refused) in [
            (APPEARANCE_MODE, serde_json::json!("sepia")),
            (APPEARANCE_SHOW_ICONS, serde_json::json!("true")),
            (SIDEBAR_INITIAL_WIDTH, serde_json::json!(23)),
            (SESSION_CONTENT_WIDTH, serde_json::json!(49)),
            (BROKER_MAX_DEPTH, serde_json::json!(0)),
            (BROKER_MAX_DEPTH, serde_json::json!(4_294_967_296_u64)),
            (SERVING_PORT, serde_json::json!(65_536)),
            (DERIVATION_ERRAND, serde_json::json!("sometimes")),
        ] {
            assert_eq!(setting(key).pin(&refused), None, "{key} refuses {refused}");
        }
    }

    /// A file's old modification time, far outside any window in which a stamp
    /// is too recent to trust.
    fn long_ago() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    fn age(path: &Path) {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open the file")
            .set_modified(long_ago())
            .expect("set its modification time");
    }

    /// A stamp tells apart what a document's length, time, or being there at all
    /// tells apart, and an edit of the same length and time in place it cannot.
    #[test]
    fn a_stamp_tells_apart_what_a_documents_time_and_length_do_and_nothing_else() {
        let root = tempfile::tempdir().expect("create a config root");
        let documents = ConfigDocuments::new(Some(root.path()));
        let document = root.path().join(PRIMARY_CONFIG_FILE);
        let absent = documents.stamps();
        assert_eq!(absent, documents.stamps());
        assert!(!absent.modified_within(Duration::from_secs(5), SystemTime::now()));

        fs::write(&document, "{}\n").unwrap();
        age(&document);
        let stamped = documents.stamps();
        assert_ne!(stamped, absent, "a document appearing changes it");
        assert_eq!(stamped, documents.stamps());

        fs::write(&document, "{ }\n").unwrap();
        age(&document);
        assert_ne!(documents.stamps(), stamped, "another length changes it");
        let longer = documents.stamps();

        fs::write(&document, "{  }").unwrap();
        age(&document);
        assert_eq!(
            documents.stamps(),
            longer,
            "an edit in place of the same length and time cannot be told from none, which is what \
             reading regardless every so often is for"
        );
    }

    /// A stamp modified a moment ago is too soon to trust, and one modified
    /// long ago is not, nor is one whose time stands ahead of the clock.
    #[test]
    fn a_stamp_modified_recently_or_ahead_of_the_clock_is_too_soon_to_trust() {
        let root = tempfile::tempdir().expect("create a config root");
        let documents = ConfigDocuments::new(Some(root.path()));
        let document = root.path().join(PRIMARY_CONFIG_FILE);
        fs::write(&document, "{}\n").unwrap();
        let recently = Duration::from_secs(5);
        assert!(
            documents
                .stamps()
                .modified_within(recently, SystemTime::now())
        );

        age(&document);
        let stamps = documents.stamps();
        assert!(!stamps.modified_within(recently, SystemTime::now()));
        assert!(
            stamps.modified_within(recently, long_ago() - Duration::from_secs(60)),
            "a clock behind the file's time cannot say how long ago it was"
        );
    }

    /// A document a dotfile manager links here is judged by what the link
    /// reaches: a file renamed over the target, and the link pointed at another
    /// file of the same length and time, each say it changed.
    #[cfg(unix)]
    #[test]
    fn a_stamp_follows_a_link_and_tells_apart_the_files_it_reaches() {
        let root = tempfile::tempdir().expect("create a config root");
        let dotfiles = tempfile::tempdir().expect("create a dotfiles directory");
        let documents = ConfigDocuments::new(Some(root.path()));
        let link = root.path().join(PRIMARY_CONFIG_FILE);
        let target = dotfiles.path().join("shaman.jsonc");
        fs::write(&target, "{}\n").unwrap();
        age(&target);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let first = documents.stamps();

        let saved = dotfiles.path().join("saved");
        fs::write(&saved, "{}\n").unwrap();
        age(&saved);
        fs::rename(&saved, &target).unwrap();
        let renamed = documents.stamps();
        assert_ne!(renamed, first, "a file renamed over what the link reaches");

        let generation = dotfiles.path().join("generation");
        fs::write(&generation, "{}\n").unwrap();
        age(&generation);
        let pointing = root.path().join("pointing");
        std::os::unix::fs::symlink(&generation, &pointing).unwrap();
        fs::rename(&pointing, &link).unwrap();
        assert_ne!(documents.stamps(), renamed, "the link pointed elsewhere");
    }

    /// What the list of Relays says it takes is what a Server can hold, and
    /// it takes that the way every other surface taking a Relay's address does.
    #[test]
    fn the_relays_list_takes_what_a_server_can_hold_and_writes_it_one_way() {
        assert!(
            SERVING_RELAYS_LIST
                .entry()
                .contains(&crate::protocol::MAX_TOLD_RELAY_LEN.to_string())
        );
        let longest = crate::protocol::MAX_TOLD_RELAY_LEN - "https://.test".len();
        let at_most = format!("https://{}.test", "a".repeat(longest));
        let too_long = format!("https://{}.test", "a".repeat(longest + 1));
        assert!(SERVING_RELAYS_LIST.admits(&at_most));
        assert!(!SERVING_RELAYS_LIST.admits(&too_long));

        assert_eq!(
            holdable_relay_addresses(vec![
                "b.example.test".to_owned(),
                "a.example.test:443".to_owned(),
                "https://B.example.test/".to_owned(),
            ]),
            ["https://b.example.test", "https://a.example.test"],
            "each once, where it first stands"
        );
        let descriptor = setting(SERVING_RELAYS);
        let in_force = EffectiveSettings {
            serving: crate::protocol::ServingSettings {
                relays: vec!["https://a.example.test".to_owned()],
                ..Default::default()
            },
            ..EffectiveSettings::default()
        };
        assert_eq!(
            descriptor.pin(&descriptor.value(&in_force)),
            Some(SettingMutation::ServingRelays {
                value: Some(in_force.serving.relays),
            }),
            "what is in force is spelled as a pin of itself"
        );
    }

    #[test]
    fn every_setting_keeps_company_with_a_group_named_once() {
        let names = SettingGroup::ALL.map(SettingGroup::name);
        for (index, name) in names.iter().enumerate() {
            assert!(!names[..index].contains(name), "{name} names two groups");
            assert_eq!(SettingGroup::named(name), Some(SettingGroup::ALL[index]));
        }
        for descriptor in SCHEMA {
            assert!(
                SettingGroup::ALL.contains(&descriptor.group),
                "{}'s group is among every group",
                descriptor.key
            );
        }
        assert_eq!(SettingGroup::named("Appearance"), None);
    }

    /// The keys of every Setting declaring what `matches` says of a
    /// Sidekick's access, in schema order.
    fn declaring(matches: impl Fn(SidekickAccess) -> bool) -> Vec<&'static str> {
        SCHEMA
            .iter()
            .filter(|descriptor| matches(descriptor.sidekick))
            .map(|descriptor| descriptor.key)
            .collect()
    }

    /// Every Setting among the Serving settings — read off them, whatever its
    /// key — is hidden from a Sidekick, so a Setting added there under another
    /// key fails here rather than reaching one (ADR 0043).
    #[test]
    fn every_setting_among_the_serving_settings_is_hidden_from_a_sidekick() {
        let defaults = EffectiveSettings::default();
        // Every field moved off its default, written out whole so a field
        // added to the Serving settings must be moved here too.
        let moved = EffectiveSettings {
            serving: crate::protocol::ServingSettings {
                enabled: !defaults.serving.enabled,
                listener: !defaults.serving.listener,
                port: defaults.serving.port.wrapping_add(1),
                udp_port: crate::protocol::ServingUdpPort::Fixed(
                    std::num::NonZeroU16::new(8443).expect("8443 is nonzero"),
                ),
                bind_address: if defaults.serving.bind_address.is_loopback() {
                    IpAddr::V6(Ipv6Addr::UNSPECIFIED)
                } else {
                    IpAddr::V4(Ipv4Addr::LOCALHOST)
                },
                relays: vec!["https://relay.example.com".to_owned()],
                hostnames: vec!["workstation.example".to_owned()],
                discovery: !defaults.serving.discovery,
            },
            ..defaults.clone()
        };
        let mut followed = Vec::new();
        for descriptor in SCHEMA {
            if descriptor.value(&defaults) != descriptor.value(&moved) {
                followed.push(descriptor.key);
                assert_eq!(
                    descriptor.sidekick,
                    SidekickAccess::Hidden,
                    "{} governs serving, so no sidekick reads or changes it",
                    descriptor.key
                );
            }
        }
        assert_eq!(
            followed,
            [
                SERVING_ENABLED,
                SERVING_LISTENER,
                SERVING_PORT,
                SERVING_UDP_PORT,
                SERVING_BIND_ADDRESS,
                SERVING_RELAYS,
                SERVING_HOSTNAMES,
                SERVING_DISCOVERY
            ]
        );
    }

    /// Which Settings an edit of the document by anything else reaches at once,
    /// stated whole, so following another is a deliberate change here as well
    /// as in the schema (ADR 0067). Nothing that opens this machine or widens
    /// what an Agent may do belongs here.
    #[test]
    fn only_the_relays_pinned_follow_an_outside_edit_of_the_document() {
        let followed = SCHEMA
            .iter()
            .filter(|descriptor| descriptor.outside_edit() == OutsideEdit::Followed)
            .map(|descriptor| descriptor.key)
            .collect::<Vec<_>>();
        assert_eq!(followed, [SERVING_RELAYS, SERVER_DESCRIPTION]);
    }

    /// Every Setting's value can be carried from one view to another through
    /// its own spelling, so what is followed or changed arrives as the stack
    /// read it, whatever kind of value it holds.
    #[test]
    fn every_settings_value_is_carried_whole_by_its_own_spelling() {
        for descriptor in SCHEMA {
            let values = descriptor
                .values
                .named()
                .iter()
                .map(pinned_json)
                .chain([descriptor.value(&EffectiveSettings::default())]);
            for value in values {
                let mut from = EffectiveSettings::default();
                apply(descriptor, &mut from, &value);
                let mut carried = EffectiveSettings::default();
                assert_eq!(
                    apply(descriptor, &mut carried, &descriptor.value(&from)),
                    Applied::Whole,
                    "{} takes back {value}",
                    descriptor.key
                );
                assert_eq!(carried, from, "{} carries {value}", descriptor.key);
            }
        }
    }

    /// A key this Server just changed is taken from the stack, with what is
    /// followed, and nothing else moves: the others keep their value and their
    /// pin, a diagnostic names each without its value, and that diagnostic is
    /// gone again once the stack and what is in force agree.
    #[test]
    fn what_comes_into_force_is_what_was_changed_and_what_is_followed() {
        let document = PathBuf::from("shaman.jsonc");
        let in_force = SettingsSnapshot::default();
        let said = |port: u16, relays: &[&str]| {
            let mut said = SettingsSnapshot::default();
            said.settings.serving.port = port;
            said.settings.serving.relays = relays.iter().map(|relay| (*relay).to_owned()).collect();
            said.pinned
                .insert(SERVING_PORT.to_owned(), document.clone());
            said.pinned
                .insert(SERVING_RELAYS.to_owned(), document.clone());
            said
        };
        let relay = "https://relay.example.test";

        let looked = next_in_force(&in_force, said(9443, &[relay]), &[]);
        assert_eq!(looked.settings.serving.port, in_force.settings.serving.port);
        assert_eq!(looked.settings.serving.relays, [relay]);
        assert_eq!(looked.pinned_keys(), [SERVING_RELAYS]);
        let [waiting] = looked.diagnostics.as_slice() else {
            panic!("one diagnostic for one key: {:?}", looked.diagnostics);
        };
        assert_eq!(waiting.severity, SettingsDiagnosticSeverity::AtNextStart);
        assert_eq!(waiting.key.as_deref(), Some(SERVING_PORT));
        assert!(!waiting.message.contains("9443"), "{}", waiting.message);

        let changed = next_in_force(&looked, said(9443, &[relay]), &[SERVING_PORT]);
        assert_eq!(changed.settings.serving.port, 9443);
        assert_eq!(changed.pinned_keys(), [SERVING_PORT, SERVING_RELAYS]);
        assert_eq!(changed.diagnostics, []);
        assert_eq!(
            next_in_force(&changed, said(9443, &[relay]), &[]),
            changed,
            "reading again changes nothing, so a look adopts nothing more"
        );
    }

    /// A document that cannot be read whole holds everything in force, what is
    /// followed among it, since it says nothing of what it pins; one that has
    /// gone says the followed Settings are pinned no longer and only tells of
    /// the rest.
    #[test]
    fn a_broken_document_holds_everything_and_a_missing_one_only_what_is_not_followed() {
        let root = tempfile::tempdir().expect("create a config root");
        let documents = ConfigDocuments::new(Some(root.path()));
        let document = root.path().join(PRIMARY_CONFIG_FILE);
        let relay = "https://relay.example.test";
        fs::write(
            &document,
            format!("{{ \"serving\": {{ \"port\": 9443, \"relays\": [\"{relay}\"] }} }}"),
        )
        .unwrap();
        let in_force = documents.load();

        fs::write(&document, "{ \"serving\": ").unwrap();
        let broken = documents.read_again(&in_force);
        assert_eq!(broken.settings, in_force.settings);
        assert_eq!(broken.pinned, in_force.pinned);
        assert_eq!(broken.diagnostics.len(), 1, "{:?}", broken.diagnostics);
        assert_eq!(
            broken.diagnostics[0].severity,
            SettingsDiagnosticSeverity::Error
        );

        fs::remove_file(&document).unwrap();
        let missing = documents.read_again(&in_force);
        assert_eq!(missing.settings.serving.relays, [] as [String; 0]);
        assert_eq!(missing.settings.serving.port, 9443);
        assert_eq!(missing.pinned_keys(), [SERVING_PORT]);
        assert_eq!(
            missing
                .diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.severity, diagnostic.key.as_deref()))
                .collect::<Vec<_>>(),
            [(SettingsDiagnosticSeverity::AtNextStart, Some(SERVING_PORT))]
        );
    }

    /// Roots a document is merely ahead of are as much the user's word as they
    /// were: the guard on taking anything away under them is for a document
    /// that could not be read whole.
    #[test]
    fn a_document_ahead_of_what_is_in_force_leaves_the_workspace_roots_named_whole() {
        let mut snapshot = SettingsSnapshot::default();
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::AtNextStart,
            file: PathBuf::from("shaman.jsonc"),
            key: Some(WORKSPACE_ROOTS.to_owned()),
            message: String::new(),
        });
        assert!(workspace_roots_named_whole(&snapshot).is_some());
    }

    /// A Setting keyed under a namespace reserved for Serving and Pairing is
    /// hidden from a Sidekick by its own declaration as well as by the
    /// namespace, so one added there later that declares otherwise fails here.
    #[test]
    fn every_setting_in_a_namespace_reserved_for_serving_and_pairing_is_hidden() {
        for descriptor in SCHEMA {
            if is_reserved_for_serving_and_pairing(descriptor.key) {
                assert_eq!(
                    descriptor.sidekick,
                    SidekickAccess::Hidden,
                    "{} is keyed where serving and pairing are",
                    descriptor.key
                );
            }
        }
        for reserved in ["pairing.inviteLifetime", "serving.tls", "Serving.Port"] {
            assert!(
                is_reserved_for_serving_and_pairing(reserved),
                "{reserved} is reserved, whether or not a setting is keyed so"
            );
        }
        for open in ["servings.enabled", "broker.serving", "appearance.mode"] {
            assert!(
                !is_reserved_for_serving_and_pairing(open),
                "{open} is not: a namespace is matched whole, and only first"
            );
        }
    }

    /// Every Setting that moves a Provider's Approval Posture is one a Sidekick
    /// reads without changing, and every Setting declaring itself part of a
    /// posture moves one, so neither can drift from what the posture reads.
    #[test]
    fn every_setting_an_approval_posture_is_made_of_is_read_only_to_a_sidekick() {
        let providers = SCHEMA
            .iter()
            .filter_map(|descriptor| {
                descriptor
                    .key
                    .strip_prefix("provider.")
                    .and_then(|rest| rest.strip_suffix(".enabled"))
            })
            .map(ProviderId::new)
            .collect::<Vec<_>>();
        let postures = |settings: &EffectiveSettings| {
            providers
                .iter()
                .map(|provider| {
                    crate::protocol::ApprovalPosture::for_provider(provider, None, settings)
                })
                .collect::<Vec<_>>()
        };
        let defaults = EffectiveSettings::default();
        let mut moving = Vec::new();
        for descriptor in SCHEMA {
            let moves_a_posture = descriptor.values.named().iter().any(|choice| {
                let mut settings = defaults.clone();
                apply(descriptor, &mut settings, &pinned_json(choice));
                postures(&settings) != postures(&defaults)
            });
            if moves_a_posture {
                moving.push(descriptor.key);
                assert_eq!(
                    descriptor.sidekick,
                    crate::protocol::settings::APPROVAL_POSTURE_ACCESS,
                    "{} moves an approval posture, which no sidekick changes",
                    descriptor.key
                );
            }
        }
        assert_eq!(
            moving,
            declaring(|access| access == crate::protocol::settings::APPROVAL_POSTURE_ACCESS)
        );
    }

    /// What a Sidekick may do with every Setting, stated whole, so moving a
    /// Setting from one kind of access to another is a deliberate change here
    /// as well as in the schema — and a Setting added to the schema has
    /// declared its access to compile at all, since a descriptor has no
    /// default to fall back on.
    #[test]
    fn a_sidekick_reads_and_changes_every_setting_but_those_declared_otherwise() {
        assert_eq!(
            declaring(|access| access == SidekickAccess::Hidden),
            [
                "serving.enabled",
                "serving.listener",
                "serving.port",
                "serving.udpPort",
                "serving.bindAddress",
                "serving.relays",
                "serving.hostnames",
                "serving.discovery"
            ]
        );
        assert_eq!(
            declaring(|access| matches!(access, SidekickAccess::ReadOnly { .. })),
            [
                "visuals.display",
                "worktree.autoReclaim",
                "workspace.roots",
                "sourceControl.writingStyle",
                "sourceControl.writingStyleInstructions",
                "provider.codex.approvalPolicy",
                "provider.codex.sandboxMode",
                "provider.copilot.permissions",
                "provider.claude.permissionMode",
                "broker.crossWorkspaceSubagents",
                "broker.forgeWrites",
                "broker.subagentInactivityTimeout",
                "networkMap.tailscale",
                "forge.hosts",
                "provider.copilot.fusionTiers",
                "compaction.scheduled.enabled",
                "compaction.scheduled.minimumPenalty",
                "compaction.scheduled.sessions",
                "interactive_pairing",
                "updates.mode",
                "visuals.previewBrowser",
            ]
        );
        assert_eq!(
            declaring(|access| access == SidekickAccess::ReadAndChange).len(),
            SCHEMA.len() - 29
        );
        for descriptor in SCHEMA {
            if let SidekickAccess::ReadOnly { why } = descriptor.sidekick {
                assert!(
                    why.starts_with(char::is_lowercase) && !why.ends_with('.'),
                    "{}'s reason reads after \"since\": {why:?}",
                    descriptor.key
                );
            }
        }
    }

    /// Which Client each Client Setting governs is declared, never read off
    /// its key. The TUI's are the eight the spec names (B5 of #824): most
    /// measure in columns or work around something a terminal lacks, and
    /// the theme and the landing page are the TUI's because the desktop app
    /// paints its own and draws no banner. The desktop app's are its row
    /// density and its Notifications, and every other governs every Client.
    #[test]
    fn a_client_setting_governs_every_client_unless_it_declares_the_tui_or_the_desktop_app() {
        let governing = |scope: SettingScope| {
            SCHEMA
                .iter()
                .filter(|descriptor| descriptor.scope == scope)
                .map(|descriptor| descriptor.key)
                .collect::<Vec<_>>()
        };
        let mut tui = governing(SettingScope::TUI);
        tui.sort_unstable();
        assert_eq!(
            tui,
            [
                "appearance.landingPage",
                "appearance.showIcons",
                "appearance.theme",
                "aside.initialWidth",
                "session.contentWidth",
                "sidebar.initialWidth",
                "textSelection.copy",
                "transcript.imagePreviews",
            ]
        );
        assert_eq!(
            governing(SettingScope::DESKTOP),
            [
                "visuals.display",
                "notifications.events",
                "networkMap.tailscale",
            ]
        );
        for key in [
            "appearance.mode",
            "composer.collapsePastes",
            "sidebar.initialScope",
            "sidebar.rowDensity",
        ] {
            assert_eq!(setting(key).scope, SettingScope::EVERY_CLIENT, "{key}");
        }
        for descriptor in SCHEMA {
            let (tui, desktop) = (
                descriptor.scope.offered_to(ClientKind::Tui),
                descriptor.scope.offered_to(ClientKind::Desktop),
            );
            match descriptor.scope {
                SettingScope::Client {
                    only: Some(ClientKind::Tui),
                } => assert!(tui && !desktop, "{}", descriptor.key),
                SettingScope::Client {
                    only: Some(ClientKind::Desktop),
                } => assert!(!tui && desktop, "{}", descriptor.key),
                SettingScope::Client { only: None } | SettingScope::Server => {
                    assert!(tui && desktop, "{}", descriptor.key)
                }
            }
        }
    }

    /// Each desktop Setting is open to a Sidekick and takes its own values,
    /// beginning on the first, and nothing else.
    #[test]
    fn each_desktop_setting_takes_its_values_and_refuses_others() {
        for (key, values, group) in [
            (
                SIDEBAR_ROW_DENSITY,
                ["detailed", "balanced", "compact"],
                SettingGroup::General,
            ),
            (
                NOTIFICATIONS_EVENTS,
                ["all", "attention", "none"],
                SettingGroup::General,
            ),
        ] {
            let descriptor = setting(key);
            assert_eq!(descriptor.group, group, "{key}");
            assert_eq!(descriptor.sidekick, SidekickAccess::ReadAndChange, "{key}");
            assert_eq!(
                descriptor
                    .values
                    .named()
                    .iter()
                    .map(|choice| choice.value)
                    .collect::<Vec<_>>(),
                values,
                "{key}"
            );
            assert_eq!(
                descriptor.value(&EffectiveSettings::default()),
                Value::from(values[0]),
                "{key} begins on its first value"
            );
            for value in values {
                assert!(
                    descriptor.pin(&Value::from(value)).is_some(),
                    "{key} takes {value}"
                );
            }
            for refused in [json!("loud"), json!(true), json!(2), Value::Null] {
                assert_eq!(descriptor.pin(&refused), None, "{key} refuses {refused}");
            }
        }
        assert_eq!(setting(SIDEBAR_ROW_DENSITY).label, "Sidebar row density");
        assert_eq!(
            setting(SIDEBAR_ROW_DENSITY).description,
            "How many lines an active session's row takes: three, two or one"
        );
    }

    /// The Workspace Roots' list editor, read off the Setting itself.
    fn workspace_roots_list() -> TextListSettingChoice {
        let Some(SettingChoiceSurface::TextList(list)) = setting(WORKSPACE_ROOTS).chosen_at()
        else {
            panic!("the workspace roots are chosen at the list editor");
        };
        list
    }

    /// A Workspace Root names one directory on this machine: absolute as the
    /// platform under test judges a path — drive-rooted on Windows, where a
    /// POSIX path is relative — or beginning with `~`. Nothing need be there.
    #[test]
    fn a_workspace_root_is_absolute_or_begins_with_a_tilde_and_need_not_exist() {
        let list = workspace_roots_list();
        let admitted = ["~", "~/src", "~\\src", ABSOLUTE_ROOT, NOWHERE_ROOT];
        assert_eq!(
            list.accept(admitted.map(str::to_owned).to_vec()),
            Ok(SettingMutation::WorkspaceRoots {
                value: Some(admitted.map(str::to_owned).to_vec()),
            }),
            "every one of them is pinned, whole, by one mutation"
        );
        for relative in [
            "projects",
            "./projects",
            "../work",
            "",
            " ",
            RELATIVE_ELSEWHERE,
        ] {
            assert_eq!(
                list.accept(vec!["~/src".to_owned(), relative.to_owned()]),
                Err(RefusedEntry {
                    index: 1,
                    reason: format!(
                        "\"{relative}\" is not an absolute path or a path beginning with ~"
                    ),
                }),
                "{relative:?} is refused, by name"
            );
        }
    }

    /// A Config Document's list is held to the editor's own rule, each entry
    /// it refuses ignored alone, naming it as the document spells it.
    #[test]
    fn a_documents_workspace_roots_are_held_to_the_editors_rule_entry_by_entry() {
        let descriptor = setting(WORKSPACE_ROOTS);
        let mut settings = EffectiveSettings::default();
        assert_eq!(
            apply(
                descriptor,
                &mut settings,
                &serde_json::json!(["~/src", "projects", ABSOLUTE_ROOT, null])
            ),
            Applied::Partly(vec![
                "ignored the entry \"projects\" because it is not an absolute path or a path \
                 beginning with ~"
                    .to_owned(),
                "ignored the entry null because it is not an absolute path or a path beginning \
                 with ~"
                    .to_owned(),
            ])
        );
        assert_eq!(settings.workspace.roots, ["~/src", ABSOLUTE_ROOT]);
        assert_eq!(
            descriptor.pin(&serde_json::json!(["~/src", "projects"])),
            None,
            "a list with an entry the setting refuses pins nothing for a sidekick"
        );
        assert_eq!(
            descriptor.spelling(&settings).as_deref(),
            Some(format!("~/src, {ABSOLUTE_ROOT}").as_str())
        );
        assert_eq!(
            descriptor
                .spelling(&EffectiveSettings::default())
                .as_deref(),
            Some("none")
        );
    }

    /// Writing instructions longer than they may run are refused as they are
    /// pinned, and ignored with a diagnostic where a document holds them.
    #[test]
    fn writing_instructions_too_long_are_refused_and_never_take_effect() {
        let root = tempfile::tempdir().expect("create a config root");
        let documents = ConfigDocuments::new(Some(root.path()));
        let pin = |text: String| SettingMutation::SourceControlWritingStyleInstructions {
            value: Some(text),
        };
        let pinned = documents
            .mutate(&pin("Be brief.\nNo emoji.".into()), &documents.load())
            .expect("pin instructions");
        assert_eq!(
            pinned.settings.source_control.writing_style_instructions,
            "Be brief.\nNo emoji."
        );
        let refused = documents
            .mutate(&pin("x".repeat(2_001)), &pinned)
            .expect_err("they are too long");
        assert_eq!(
            refused.to_string(),
            "sourceControl.writingStyleInstructions was not changed, because it may run to \
             2,000 characters at most"
        );
        fs::write(
            root.path().join(PRIMARY_CONFIG_FILE),
            serde_json::json!({
                "sourceControl": { "writingStyleInstructions": "x".repeat(2_001) }
            })
            .to_string(),
        )
        .expect("write a document");
        let loaded = documents.load();
        assert_eq!(
            loaded.settings.source_control.writing_style_instructions,
            ""
        );
        assert_eq!(loaded.diagnostics.len(), 1, "{:?}", loaded.diagnostics);
    }

    #[test]
    fn resetting_a_setting_unpins_the_key_that_setting_owns() {
        for descriptor in every_setting() {
            let (key, value) = pin_for(&descriptor.reset);
            assert_eq!(key, descriptor.key);
            assert_eq!(value, None, "a reset never writes a value");
        }
    }

    /// What a Client reads as a Setting's built-in default from its descriptor
    /// alone is what the Server holds wherever nothing pins it: with no Config
    /// Document, with one that pins nothing, and once a pin of any other value
    /// is taken out again, each value it names and one its editor admits.
    #[test]
    fn every_setting_holds_the_default_its_descriptor_names_wherever_nothing_pins_it() {
        let root = tempfile::tempdir().expect("create a config root");
        let documents = ConfigDocuments::new(Some(root.path()));
        let holds_defaults = |snapshot: &SettingsSnapshot, unpinned: &str| {
            for descriptor in every_setting() {
                assert!(
                    descriptor.holds_default(&snapshot.settings),
                    "{} {unpinned} holds {:?}, not the default its descriptor names, {:?}",
                    descriptor.key,
                    descriptor.value(&snapshot.settings),
                    pin_for(&descriptor.built_in_default()).1,
                );
            }
        };
        holds_defaults(&documents.load(), "with no config document");
        fs::write(root.path().join(PRIMARY_CONFIG_FILE), "{}\n").expect("write a document");
        let mut in_force = documents.load();
        holds_defaults(&in_force, "in a document pinning nothing");
        for descriptor in SCHEMA {
            let default = descriptor.built_in_default();
            let mut pins = descriptor
                .values
                .named()
                .iter()
                .map(SettingChoice::mutation)
                .chain(descriptor.chosen_at().map(admitted_pin))
                .filter(|pin| *pin != default)
                .collect::<Vec<_>>();
            if pins.is_empty()
                && let Some(pin) = descriptor.pin(&Value::String("a test description".to_owned()))
                && pin != default
            {
                pins.push(pin);
            }
            // An object-valued Setting, the Forge Hosts', takes an object.
            if pins.is_empty()
                && let Some(pin) =
                    descriptor.pin(&serde_json::json!({ "ghe.example.test": { "enabled": false } }))
                && pin != default
            {
                pins.push(pin);
            }
            assert!(
                !pins.is_empty(),
                "{} offers no value but its default",
                descriptor.key
            );
            for pin in pins {
                let pinned = documents
                    .mutate(&pin, &in_force)
                    .expect("pin a value other than the default");
                assert!(
                    !descriptor.holds_default(&pinned.settings),
                    "{} pinned by {pin:?} still reads as its default",
                    descriptor.key,
                );
                in_force = documents
                    .mutate(&descriptor.reset, &pinned)
                    .expect("take the pin out");
                holds_defaults(&in_force, &format!("once {pin:?} is unpinned"));
            }
        }
        assert!(in_force.pinned.is_empty(), "{:?}", in_force.pinned);
    }

    /// A pin `surface` admits of a value other than the built-in default: one
    /// step on from the number a numeric editor opens on, a list of one entry
    /// the list takes, a Theme or an Agent Selection of the test's own.
    fn admitted_pin(surface: SettingChoiceSurface) -> SettingMutation {
        let defaults = EffectiveSettings::default();
        match surface {
            SettingChoiceSurface::Numeric(numeric) => {
                let seed = numeric
                    .seed(&defaults)
                    .parse::<u64>()
                    .expect("a numeric editor opens on a number");
                numeric
                    .accept(&(seed + 1).to_string())
                    .or_else(|_| numeric.accept(&(seed - 1).to_string()))
                    .expect("a numeric editor admits a number beside its seed")
            }
            SettingChoiceSurface::TextList(list) => [
                ABSOLUTE_ROOT,
                "https://relay.example.test",
                "workstation.example",
            ]
            .into_iter()
            .find_map(|entry| list.accept(vec![entry.to_owned()]).ok())
            .expect("a list takes one of the test's entries"),
            SettingChoiceSurface::Text(text) => text
                .accept("a few words of the test's")
                .expect("a text editor admits a few words"),
            SettingChoiceSurface::Theme { pin, .. } => pin("a-theme-of-the-tests".to_owned()),
            SettingChoiceSurface::AgentSelection { pin, .. } => pin(AgentSelection {
                provider: ProviderId::new("codex"),
                model: ModelId::new("a-model-of-the-tests"),
                options: Vec::new(),
            }),
        }
    }

    /// Workspace Roots rooted for the platform under test, one on a drive
    /// that is not there: a Root need not exist.
    #[cfg(windows)]
    const ABSOLUTE_ROOT: &str = r"C:\Users\user\src";
    #[cfg(windows)]
    const NOWHERE_ROOT: &str = r"Q:\unplugged\work";
    #[cfg(not(windows))]
    const ABSOLUTE_ROOT: &str = "/home/user/src";
    #[cfg(not(windows))]
    const NOWHERE_ROOT: &str = "/Volumes/unplugged/work";

    /// A path absolute on the other platforms but not this one: Windows reads
    /// a path with no drive as relative, and POSIX a drive-rooted one.
    #[cfg(windows)]
    const RELATIVE_ELSEWHERE: &str = "/home/user/src";
    #[cfg(not(windows))]
    const RELATIVE_ELSEWHERE: &str = r"C:\Users\user\src";

    #[test]
    fn serving_hostnames_and_discovery_load_validate_dedup_cap_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PRIMARY_CONFIG_FILE);
        let mut entries: Vec<String> = (1..=17).map(|n| format!("Host{n}.Example")).collect();
        entries.insert(1, "host1.example".to_owned());
        entries.insert(2, "192.168.1.20:7777".to_owned());
        entries.insert(3, "2130706433".to_owned());
        entries.insert(4, "https://edge.example".to_owned());
        entries.insert(5, "Büro.Example.:443".to_owned());
        let doc = serde_json::json!({
            "serving": {
                "hostnames": entries,
                "discovery": false
            }
        });
        fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();

        let loaded = load(Some(dir.path()));
        assert!(!loaded.settings.serving.discovery);
        assert_eq!(
            loaded.settings.serving.hostnames.len(),
            crate::protocol::MAX_DIRECT_HOSTNAMES
        );
        assert_eq!(loaded.settings.serving.hostnames[0], "Host1.Example");
        assert_eq!(loaded.settings.serving.hostnames[1], "Büro.Example.:443");
        let messages: Vec<&str> = loaded
            .diagnostics
            .iter()
            .filter(|d| d.key.as_deref() == Some(SERVING_HOSTNAMES))
            .map(|d| d.message.as_str())
            .collect();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("already names the same hostname")),
            "expected canonical duplicate diagnostic: {messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("IP address")),
            "expected IP rejection diagnostic: {messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("URL scheme")),
            "expected URL rejection diagnostic: {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("at most 16 serving hostnames")),
            "expected max-16 diagnostic: {messages:?}"
        );
        assert_eq!(
            setting(SERVING_HOSTNAMES).outside_edit(),
            OutsideEdit::AtNextStart
        );
        assert_eq!(
            setting(SERVING_DISCOVERY).outside_edit(),
            OutsideEdit::AtNextStart
        );
    }

    #[test]
    fn visuals_preview_browser_loads_pins_resets_and_rejects_unknown_values() {
        let dir = tempfile::tempdir().expect("config dir");
        let file = dir.path().join(PRIMARY_CONFIG_FILE);
        let docs = ConfigDocuments::new(Some(dir.path()));

        // Default is Automatic.
        let initial = docs.load();
        assert_eq!(
            initial.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Automatic
        );

        // Pin Manual, Disabled, then reset back to Automatic.
        let manual = docs
            .mutate(
                &SettingMutation::VisualsPreviewBrowser {
                    value: Some(crate::protocol::PreviewBrowserMode::Manual),
                },
                &initial,
            )
            .expect("pin manual");
        assert_eq!(
            manual.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Manual
        );
        let disabled = docs
            .mutate(
                &SettingMutation::VisualsPreviewBrowser {
                    value: Some(crate::protocol::PreviewBrowserMode::Disabled),
                },
                &manual,
            )
            .expect("pin disabled");
        assert_eq!(
            disabled.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Disabled
        );
        let reset = docs
            .mutate(
                &SettingMutation::VisualsPreviewBrowser { value: None },
                &disabled,
            )
            .expect("reset to automatic");
        assert_eq!(
            reset.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Automatic
        );

        // Invalid value in Config Document produces a diagnostic naming accepted choices.
        fs::write(
            &file,
            "{\n  \"visuals\": { \"previewBrowser\": \"bogus\" }\n}\n",
        )
        .expect("write invalid config");
        let snap = docs.load();
        assert_eq!(
            snap.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Automatic
        );
        let diag = snap
            .diagnostics
            .iter()
            .find(|d| d.key.as_deref() == Some(VISUALS_PREVIEW_BROWSER))
            .expect("diagnostic for invalid visuals.previewBrowser");
        assert!(
            diag.message.contains("automatic")
                && diag.message.contains("manual")
                && diag.message.contains("disabled"),
            "{}",
            diag.message
        );
    }

    #[test]
    fn visuals_display_setting_pins_resets_diagnoses_and_stays_independent_of_preview_browser() {
        let dir = tempfile::tempdir().expect("config dir");
        let file = dir.path().join(PRIMARY_CONFIG_FILE);
        let docs = ConfigDocuments::new(Some(dir.path()));

        // Default is Interactive, independent of previewBrowser (Automatic).
        let initial = docs.load();
        assert_eq!(
            initial.settings.visuals.display,
            crate::protocol::VisualDisplayMode::Interactive
        );
        assert_eq!(
            initial.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Automatic
        );

        // Pin OnDemand, Static, then reset back to Interactive without disturbing previewBrowser.
        let on_demand = docs
            .mutate(
                &SettingMutation::VisualsDisplay {
                    value: Some(crate::protocol::VisualDisplayMode::OnDemand),
                },
                &initial,
            )
            .expect("pin on_demand");
        assert_eq!(
            on_demand.settings.visuals.display,
            crate::protocol::VisualDisplayMode::OnDemand
        );
        assert_eq!(
            on_demand.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Automatic
        );

        let static_mode = docs
            .mutate(
                &SettingMutation::VisualsDisplay {
                    value: Some(crate::protocol::VisualDisplayMode::Static),
                },
                &on_demand,
            )
            .expect("pin static");
        assert_eq!(
            static_mode.settings.visuals.display,
            crate::protocol::VisualDisplayMode::Static
        );

        // Changing previewBrowser leaves visuals.display untouched.
        let disabled_authoring = docs
            .mutate(
                &SettingMutation::VisualsPreviewBrowser {
                    value: Some(crate::protocol::PreviewBrowserMode::Disabled),
                },
                &static_mode,
            )
            .expect("pin previewBrowser disabled");
        assert_eq!(
            disabled_authoring.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Disabled
        );
        assert_eq!(
            disabled_authoring.settings.visuals.display,
            crate::protocol::VisualDisplayMode::Static
        );

        let reset = docs
            .mutate(
                &SettingMutation::VisualsDisplay { value: None },
                &disabled_authoring,
            )
            .expect("reset visuals.display to interactive");
        assert_eq!(
            reset.settings.visuals.display,
            crate::protocol::VisualDisplayMode::Interactive
        );
        assert_eq!(
            reset.settings.visuals.preview_browser,
            crate::protocol::PreviewBrowserMode::Disabled
        );

        // Invalid value in Config Document produces a diagnostic naming accepted choices.
        fs::write(&file, "{\n  \"visuals\": { \"display\": \"bogus\" }\n}\n")
            .expect("write invalid config");
        let snap = docs.load();
        assert_eq!(
            snap.settings.visuals.display,
            crate::protocol::VisualDisplayMode::Interactive
        );
        let diag = snap
            .diagnostics
            .iter()
            .find(|d| d.key.as_deref() == Some(VISUALS_DISPLAY))
            .expect("diagnostic for invalid visuals.display");
        assert!(
            diag.message.contains("interactive")
                && diag.message.contains("on_demand")
                && diag.message.contains("static"),
            "{}",
            diag.message
        );
    }

    #[test]
    fn serving_udp_port_pins_resets_and_rejects_zero_or_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(PRIMARY_CONFIG_FILE);
        let docs = ConfigDocuments::new(Some(dir.path()));

        let initial = docs.load();
        assert_eq!(
            initial.settings.serving.udp_port,
            crate::protocol::ServingUdpPort::Auto
        );
        assert_eq!(setting(SERVING_UDP_PORT).sidekick, SidekickAccess::Hidden);
        assert_eq!(
            setting(SERVING_UDP_PORT).outside_edit(),
            OutsideEdit::AtNextStart
        );

        let fixed = std::num::NonZeroU16::new(9443).unwrap();
        let pinned = docs
            .mutate(
                &SettingMutation::ServingUdpPort {
                    value: Some(crate::protocol::ServingUdpPort::Fixed(fixed)),
                },
                &initial,
            )
            .expect("pin fixed serving.udpPort");
        assert_eq!(
            pinned.settings.serving.udp_port,
            crate::protocol::ServingUdpPort::Fixed(fixed)
        );
        assert!(pinned.diagnostics.is_empty());

        let auto = docs
            .mutate(
                &SettingMutation::ServingUdpPort {
                    value: Some(crate::protocol::ServingUdpPort::Auto),
                },
                &pinned,
            )
            .expect("pin auto serving.udpPort");
        assert_eq!(
            auto.settings.serving.udp_port,
            crate::protocol::ServingUdpPort::Auto
        );

        let reset = docs
            .mutate(&SettingMutation::ServingUdpPort { value: None }, &auto)
            .expect("reset serving.udpPort");
        assert_eq!(
            reset.settings.serving.udp_port,
            crate::protocol::ServingUdpPort::Auto
        );
        assert!(!reset.pinned_keys().contains(&SERVING_UDP_PORT));

        for invalid in [
            serde_json::json!(0),
            serde_json::json!(65_536),
            serde_json::json!("bogus"),
            serde_json::json!(false),
        ] {
            fs::write(
                &file,
                serde_json::json!({ "serving": { "udpPort": invalid } }).to_string(),
            )
            .unwrap();
            let loaded = docs.load();
            assert_eq!(
                loaded.settings.serving.udp_port,
                crate::protocol::ServingUdpPort::Auto
            );
            assert!(
                loaded
                    .diagnostics
                    .iter()
                    .any(|d| d.key.as_deref() == Some(SERVING_UDP_PORT)),
                "expected diagnostic for invalid serving.udpPort={invalid}"
            );
        }
    }
}
