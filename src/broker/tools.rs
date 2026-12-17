//! The Tools the Broker offers, each described once and answered in Shaman's
//! own terms. Nothing here knows MCP: the transport in [`super::mcp`] turns a
//! [`BrokerTool`]'s description into what `tools/list` lists and routes a
//! `tools/call` into [`BrokerTools::call`].
//!
//! Which caller is offered a Tool is part of the Tool's own description
//! ([`BrokerTool::is_offered_to`]), read against the caller's
//! [`BrokerProfile`]: every Agent is offered the Tools through which it
//! reaches any Provider, a listing of Workspaces, and a Move bounded by where
//! it works; a Sidekick those besides the Tools that work across Shaman itself
//! (ADR 0042, ADR 0051, ADR 0059); and a caller reaching Remotes `list_remotes`
//! (ADR 0095). The transport lists and dispatches by
//! [`BrokerTool::offered_to`], and the note an Agent is told names what it
//! reads, so a Sidekick's Tool is declared here and nowhere else. A Tool every
//! Agent is offered is described to each caller as it answers that caller
//! ([`BrokerTool::description`]): only a caller reaching Remotes is told of
//! them, and only one reaching other directories is offered one for a
//! Subagent to work in.

mod forge;
mod held_sidekicks;
mod memories;
mod origins;
mod session_acts;
mod session_listing;
mod session_moves;
mod session_reading;
mod settings;
mod subagent_spawns;
mod visual_guide;
mod visuals;
mod workspaces;

pub(super) use forge::{ForgeTool, any_offered as any_forge_tool_offered};
use held_sidekicks::HeldCall;
pub(super) use settings::SIDEKICK_SETTINGS_RULE;
pub(crate) use subagent_spawns::{refused_directory_words, refused_worktree_words};
use subagent_spawns::{spawn_subagent_description, spawn_subagent_schema};

use std::{borrow::Cow, time::Duration};

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::{
    BrokerCaller, BrokerCalls, BrokerProfile, BrokerRole, ForgeStanding,
    access::CallNames,
    calls::PLACED_WITHIN,
    wait::{self, WaitOutcome, WaitTimings},
};
use crate::{
    clock::ServerClock,
    issues::IssueTrackers,
    model_catalog::ModelCatalogService,
    protocol::{
        AgentSelection, BrokerForgeWrites, BrokeredDelegationDelivery, BrokeredDelegationOutcome,
        ModelAvailability, ModelCatalog, ModelDescriptor, ModelId, ModelOptionChoiceId,
        ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionValue, Outlook,
        ProviderCatalogStatus, ProviderId, ProviderModelCatalog, ProviderUnavailability, SessionId,
        SettingsSnapshot, TurnStatus,
    },
    provider::{
        BrokeredSendRefusal, BrokeredSpawnRefusal, BrokeredStop, DeliveryMode, DeliveryOutcome,
        ProviderOrchestrator, first_line,
    },
    server::operations::{OriginRefusal, RemoteSendRefusal, RemoteStopOutcome, SessionOperations},
    server::{GitActions, PullRequests},
    sessions::{
        BrokeredReadError, BrokeredSpawnCap, BrokeredSubagentReading, RemoteSubagentReading,
        RemoteTarget, SessionStore, SidekickLimit, StillRunning,
    },
};

/// One Tool the Broker offers. A new Tool is a variant here, its description
/// beside the others — who is offered it among them — what a Sidekick held to
/// a Peer's Posture Ceiling may still call it for ([`BrokerTool::while_held`]),
/// and an arm of [`BrokerTools::call`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum BrokerTool {
    ListProviders,
    SpawnSubagent,
    ReadSubagent,
    SendToSubagent,
    WaitSubagents,
    StopSubagent,
    /// Every Agent's: the Workspaces on its own Server, as compact rows — and
    /// for a caller reaching Remotes, those on a Remote, or Everywhere.
    ListWorkspaces,
    /// A caller reaching Remotes': the Remotes its own Server is paired with,
    /// and whether each answers.
    ListRemotes,
    /// Every Agent's: its own Session, or a brokered Subagent's beneath it,
    /// Moved no further than where it works — and for a Sidekick, any other
    /// Session, on its own Server or a Remote, anywhere there.
    MoveSession,
    /// Every Agent's: reads Shaman's concise visual authoring index or a
    /// focused topic guide (such as `mermaid`), available in every mode.
    ReadVisualGuide,
    /// Every Agent's: renders a self-contained inline HTML document privately
    /// in isolated sandboxed Chrome Headless Shell on the owning Server.
    PreviewVisual,
    /// Every Agent's: commits a checked preview as an immutable session-owned
    /// visual and returns a fresh visual ID and labelled `shaman-visual`
    /// Markdown reference.
    PublishVisual,
    /// Every Agent's: prepares a single offline standalone HTML file for a
    /// published session-owned visual in Shaman-managed storage and returns
    /// its prepared path alongside an authenticated download reference.
    ExportVisual,
    /// A Sidekick's: the Sessions on its own Server, a Remote, or Everywhere,
    /// as compact rows.
    ListSessions,
    /// A Sidekick's: one Session on its own Server or a Remote, read as
    /// compact text.
    ReadSession,
    /// A Sidekick's: a Prompt sent to a Session on the user's behalf.
    SendPrompt,
    /// A Sidekick's: a Session interrupted, as the user interrupts one.
    InterruptSession,
    /// A Sidekick's: a Session set aside as done for now.
    SettleSession,
    /// A Sidekick's: a settled Session brought back.
    UnsettleSession,
    /// A Sidekick's: a Session's Questionnaire answered on the user's behalf.
    AnswerQuestionnaire,
    /// A Sidekick's: a Workspace's Description set, as the user sets one.
    SetWorkspaceDescription,
    /// A Sidekick's: a Repository URL Cloned directly within a Workspace
    /// Root, as a new Workspace.
    CloneWorkspace,
    /// A Sidekick's: its own Server's Settings, by key and the value in
    /// force.
    ListSettings,
    /// A Sidekick's: one of its own Server's Settings, and what it accepts.
    DescribeSetting,
    /// A Sidekick's: one of its own Server's Settings changed, as the user
    /// changes one.
    SetSetting,
    /// A Sidekick's: a Memory stored, for every Sidekick after it.
    StoreMemory,
    /// A Sidekick's: the Memories found by their words, tags and dates, as
    /// compact rows carrying snippets.
    SearchMemory,
    /// A Sidekick's: one Memory, whole.
    RecallMemory,
    /// A Sidekick's: a Memory changed, so what is kept stays true.
    UpdateMemory,
    /// A Sidekick's: a Memory forgotten.
    ForgetMemory,
    /// One reaching a Forge's pull requests, checks and issues, each offered
    /// as [`ForgeTool::is_offered_to`] says (ADR-0112).
    Forge(ForgeTool),
}

impl BrokerTool {
    /// Every Tool, in the order `tools/list` lists those a caller is offered:
    /// every Agent's first, then a Sidekick's own, then those reaching a
    /// Forge.
    pub(super) const ALL: [Self; Self::OWN.len() + ForgeTool::ALL.len()] = {
        let mut all = [Self::ListProviders; Self::OWN.len() + ForgeTool::ALL.len()];
        let mut at = 0;
        while at < Self::OWN.len() {
            all[at] = Self::OWN[at];
            at += 1;
        }
        while at < all.len() {
            all[at] = Self::Forge(ForgeTool::ALL[at - Self::OWN.len()]);
            at += 1;
        }
        all
    };

    /// Those that work across Shaman itself.
    const OWN: [Self; 30] = [
        Self::ListProviders,
        Self::SpawnSubagent,
        Self::ReadSubagent,
        Self::SendToSubagent,
        Self::WaitSubagents,
        Self::StopSubagent,
        Self::ListWorkspaces,
        Self::ListRemotes,
        Self::MoveSession,
        Self::ReadVisualGuide,
        Self::PreviewVisual,
        Self::PublishVisual,
        Self::ExportVisual,
        Self::ListSessions,
        Self::ReadSession,
        Self::SendPrompt,
        Self::InterruptSession,
        Self::SettleSession,
        Self::UnsettleSession,
        Self::AnswerQuestionnaire,
        Self::SetWorkspaceDescription,
        Self::CloneWorkspace,
        Self::ListSettings,
        Self::DescribeSetting,
        Self::SetSetting,
        Self::StoreMemory,
        Self::SearchMemory,
        Self::RecallMemory,
        Self::UpdateMemory,
        Self::ForgetMemory,
    ];

    pub(super) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }

    /// Whether the Tool is a Sidekick's alone — one that works across Shaman
    /// itself — rather than one every Agent is offered.
    pub(super) const fn is_sidekicks(self) -> bool {
        match self {
            Self::ListSessions
            | Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SetSetting
            | Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory => true,
            Self::ListProviders
            | Self::SpawnSubagent
            | Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent
            | Self::ListWorkspaces
            | Self::ListRemotes
            | Self::MoveSession
            | Self::ReadVisualGuide
            | Self::PreviewVisual
            | Self::PublishVisual
            | Self::ExportVisual
            | Self::Forge(_) => false,
        }
    }

    /// The Tool as one reaching a Forge, where it is one.
    pub(super) const fn forge(self) -> Option<ForgeTool> {
        match self {
            Self::Forge(tool) => Some(tool),
            _ => None,
        }
    }

    /// Whether the Tool takes an `origin` from some caller: reaches a Remote's
    /// Sessions, Workspaces or Providers as well as this Server's. Only what a
    /// caller reads of or does to a Session or a Workspace, and the work it
    /// delegates there, crosses to a Remote — a Remote shares its work, not
    /// its administration (ADR 0044) — so a Tool takes one only by saying so
    /// here, and the one place an `origin` is read refuses it to every other.
    /// Which caller a Tool takes it from is [`Self::takes_origin_from`].
    pub(super) const fn takes_origin(self) -> bool {
        match self {
            Self::ListProviders
            | Self::SpawnSubagent
            | Self::ListSessions
            | Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::ListWorkspaces
            | Self::MoveSession
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace => true,
            Self::Forge(tool) => tool.is_a_sidekicks(),
            Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent
            | Self::ListRemotes
            | Self::ReadVisualGuide
            | Self::PreviewVisual
            | Self::PublishVisual
            | Self::ExportVisual
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SetSetting
            | Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory => false,
        }
    }

    /// Whether a caller offered what `profile` offers gives the Tool an
    /// `origin`: a Sidekick, to every Tool that takes one; a caller reaching
    /// Remotes otherwise, to those through which it learns of a Remote's
    /// Providers and Workspaces and delegates work there; and no one else.
    /// An ordinary Agent's `move_session` stays bounded by where it works
    /// (ADR 0059), Remotes or no.
    pub(super) const fn takes_origin_from(self, profile: BrokerProfile) -> bool {
        match self {
            Self::ListProviders | Self::SpawnSubagent | Self::ListWorkspaces => {
                profile.reaches_remotes()
            }
            Self::ListSessions
            | Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::MoveSession
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace => profile.is_sidekick(),
            Self::Forge(tool) => profile.is_sidekick() && tool.is_a_sidekicks(),
            Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent
            | Self::ListRemotes
            | Self::ReadVisualGuide
            | Self::PreviewVisual
            | Self::PublishVisual
            | Self::ExportVisual
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SetSetting
            | Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory => false,
        }
    }

    /// Whether a caller offered what `profile` offers is offered the Tool:
    /// may see it listed, and may call it.
    pub(super) fn is_offered_to(self, profile: BrokerProfile) -> bool {
        match self {
            Self::ListRemotes => profile.reaches_remotes(),
            Self::Forge(tool) => tool.is_offered_to(profile),
            Self::PreviewVisual | Self::PublishVisual => profile.html_authoring_enabled(),
            Self::ListProviders
            | Self::SpawnSubagent
            | Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent
            | Self::ListWorkspaces
            | Self::MoveSession
            | Self::ReadVisualGuide
            | Self::ExportVisual => true,
            Self::ListSessions
            | Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SetSetting
            | Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory => profile.is_sidekick(),
        }
    }

    /// The Tools a caller offered what `profile` offers is offered, in the
    /// order they are listed.
    pub(super) fn offered_to(profile: BrokerProfile) -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(move |tool| tool.is_offered_to(profile))
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::ListProviders => "list_providers",
            Self::SpawnSubagent => "spawn_subagent",
            Self::ReadSubagent => "read_subagent",
            Self::SendToSubagent => "send_to_subagent",
            Self::WaitSubagents => crate::protocol::WAIT_SUBAGENTS_TOOL,
            Self::StopSubagent => "stop_subagent",
            Self::MoveSession => "move_session",
            Self::ReadVisualGuide => crate::protocol::READ_VISUAL_GUIDE_TOOL,
            Self::PreviewVisual => crate::protocol::PREVIEW_VISUAL_TOOL,
            Self::PublishVisual => crate::protocol::PUBLISH_VISUAL_TOOL,
            Self::ExportVisual => crate::protocol::EXPORT_VISUAL_TOOL,
            Self::ListSessions => "list_sessions",
            Self::ReadSession => "read_session",
            Self::SendPrompt => "send_prompt",
            Self::InterruptSession => "interrupt_session",
            Self::SettleSession => "settle_session",
            Self::UnsettleSession => "unsettle_session",
            Self::AnswerQuestionnaire => "answer_questionnaire",
            Self::ListWorkspaces => "list_workspaces",
            Self::SetWorkspaceDescription => "set_workspace_description",
            Self::CloneWorkspace => "clone_workspace",
            Self::ListRemotes => "list_remotes",
            Self::ListSettings => "list_settings",
            Self::DescribeSetting => "describe_setting",
            Self::SetSetting => "set_setting",
            Self::StoreMemory => "store_memory",
            Self::SearchMemory => "search_memory",
            Self::RecallMemory => "recall_memory",
            Self::UpdateMemory => "update_memory",
            Self::ForgetMemory => "forget_memory",
            Self::Forge(tool) => tool.name(),
        }
    }

    /// Whether the Tool's effect is a Subagent row: spawning, sending to, and
    /// stopping a Subagent each stand in the row they open or settle, so no
    /// Provider records such a call as anything more. Every other Tool changes
    /// no row of the caller's, and is a Tool Call like any other Tool's.
    pub(super) const fn affects_a_subagent_row(self) -> bool {
        match self {
            Self::SpawnSubagent | Self::SendToSubagent | Self::StopSubagent => true,
            Self::ListProviders
            | Self::ReadSubagent
            | Self::WaitSubagents
            | Self::ListSessions
            | Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::ListWorkspaces
            | Self::MoveSession
            | Self::ReadVisualGuide
            | Self::PreviewVisual
            | Self::PublishVisual
            | Self::ExportVisual
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace
            | Self::ListRemotes
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SetSetting
            | Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory
            | Self::Forge(_) => false,
        }
    }

    /// Whether a call of the Tool is recorded by the row it opens or settles
    /// in the caller's Transcript — a Subagent's — so that no Provider
    /// records it as a Tool Call besides.
    pub(super) const fn is_recorded_by_its_row(self) -> bool {
        self.affects_a_subagent_row()
    }

    /// Whether returned MCP image blocks from this Tool stay private to the
    /// authoring workflow and must not be persisted as normal Tool Call
    /// Pictures in the Transcript.
    pub(super) const fn withholds_returned_pictures(self) -> bool {
        matches!(self, Self::PreviewVisual | Self::PublishVisual)
    }

    /// Whether invoking this Tool requires confirmed Session attribution (never
    /// falling back to a parent Session when attribution is uncertain).
    pub(super) const fn requires_certain_attribution(self) -> bool {
        matches!(
            self,
            Self::PreviewVisual | Self::PublishVisual | Self::ExportVisual
        )
    }

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::ListProviders => "List Providers",
            Self::SpawnSubagent => "Spawn Subagent",
            Self::ReadSubagent => "Read Subagent",
            Self::SendToSubagent => "Send to Subagent",
            Self::WaitSubagents => "Wait on Subagents",
            Self::StopSubagent => "Stop Subagent",
            Self::MoveSession => "Move Session",
            Self::ReadVisualGuide => "Read Visual Guide",
            Self::PreviewVisual => "Preview Visual",
            Self::PublishVisual => "Publish Visual",
            Self::ExportVisual => "Export Visual",
            Self::ListSessions => "List Sessions",
            Self::ReadSession => "Read Session",
            Self::SendPrompt => "Send Prompt",
            Self::InterruptSession => "Interrupt Session",
            Self::SettleSession => "Settle Session",
            Self::UnsettleSession => "Unsettle Session",
            Self::AnswerQuestionnaire => "Answer Questionnaire",
            Self::ListWorkspaces => "List Workspaces",
            Self::SetWorkspaceDescription => "Set Workspace Description",
            Self::CloneWorkspace => "Clone Workspace",
            Self::ListRemotes => "List Remotes",
            Self::ListSettings => "List Settings",
            Self::DescribeSetting => "Describe Setting",
            Self::SetSetting => "Set Setting",
            Self::StoreMemory => "Store Memory",
            Self::SearchMemory => "Search Memories",
            Self::RecallMemory => "Recall Memory",
            Self::UpdateMemory => "Update Memory",
            Self::ForgetMemory => "Forget Memory",
            Self::Forge(tool) => tool.title(),
        }
    }

    /// What a caller offered what `profile` offers reads about the Tool:
    /// when to use it, what it takes, and the shape of what it answers —
    /// which is stable, so an Agent may rely on it.
    pub(super) fn description(self, profile: BrokerProfile) -> Cow<'static, str> {
        let remotes = profile.reaches_remotes();
        Cow::Borrowed(match self {
            Self::ListProviders if remotes => LIST_PROVIDERS_ANYWHERE_DESCRIPTION,
            Self::ListProviders => LIST_PROVIDERS_DESCRIPTION,
            Self::SpawnSubagent => return Cow::Owned(spawn_subagent_description(profile)),
            Self::ReadSubagent if remotes => READ_ANY_SUBAGENT_DESCRIPTION,
            Self::ReadSubagent => READ_SUBAGENT_DESCRIPTION,
            Self::SendToSubagent => SEND_TO_SUBAGENT_DESCRIPTION,
            Self::WaitSubagents if remotes => WAIT_ANY_SUBAGENTS_DESCRIPTION,
            Self::WaitSubagents => WAIT_SUBAGENTS_DESCRIPTION,
            Self::StopSubagent => STOP_SUBAGENT_DESCRIPTION,
            Self::MoveSession => match profile.role() {
                BrokerRole::Sidekick => session_moves::SIDEKICK_DESCRIPTION,
                BrokerRole::Agent | BrokerRole::PeersSubagent => session_moves::DESCRIPTION,
            },
            Self::ReadVisualGuide => visual_guide::description(profile),
            Self::PreviewVisual => visuals::DESCRIPTION,
            Self::PublishVisual => visuals::PUBLISH_DESCRIPTION,
            Self::ExportVisual => visuals::EXPORT_DESCRIPTION,
            Self::ListSessions => session_listing::DESCRIPTION,
            Self::ReadSession => session_reading::DESCRIPTION,
            Self::SendPrompt => session_acts::SEND_PROMPT_DESCRIPTION,
            Self::InterruptSession => session_acts::INTERRUPT_SESSION_DESCRIPTION,
            Self::SettleSession => session_acts::SETTLE_SESSION_DESCRIPTION,
            Self::UnsettleSession => session_acts::UNSETTLE_SESSION_DESCRIPTION,
            Self::AnswerQuestionnaire => session_acts::ANSWER_QUESTIONNAIRE_DESCRIPTION,
            Self::ListWorkspaces if profile.is_sidekick() => {
                workspaces::LIST_WORKSPACES_DESCRIPTION
            }
            Self::ListWorkspaces if remotes => workspaces::LIST_ANY_WORKSPACES_DESCRIPTION,
            Self::ListWorkspaces => workspaces::LIST_THIS_SERVERS_WORKSPACES_DESCRIPTION,
            Self::SetWorkspaceDescription => workspaces::SET_WORKSPACE_DESCRIPTION_DESCRIPTION,
            Self::CloneWorkspace => workspaces::CLONE_WORKSPACE_DESCRIPTION,
            Self::ListRemotes => origins::LIST_REMOTES_DESCRIPTION,
            Self::ListSettings => settings::LIST_SETTINGS_DESCRIPTION,
            Self::DescribeSetting => settings::DESCRIBE_SETTING_DESCRIPTION,
            Self::SetSetting => settings::SET_SETTING_DESCRIPTION,
            Self::StoreMemory => memories::STORE_MEMORY_DESCRIPTION,
            Self::SearchMemory => memories::SEARCH_MEMORY_DESCRIPTION,
            Self::RecallMemory => memories::RECALL_MEMORY_DESCRIPTION,
            Self::UpdateMemory => memories::UPDATE_MEMORY_DESCRIPTION,
            Self::ForgetMemory => memories::FORGET_MEMORY_DESCRIPTION,
            Self::Forge(tool) => return Cow::Owned(tool.description(profile)),
        })
    }

    /// The JSON Schema of the Tool's arguments, as a caller offered what
    /// `profile` offers may give them.
    pub(super) fn input_schema(self, profile: BrokerProfile) -> Map<String, Value> {
        let schema = match self {
            Self::ListProviders if self.takes_origin_from(profile) => json!({
                "type": "object",
                "properties": {
                    "origin": origins::remote_property(
                        "whose Providers to list, which a Subagent spawned there runs on",
                    ),
                },
                "additionalProperties": false,
            }),
            Self::ListProviders => json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
            Self::ListRemotes => origins::list_remotes_schema(),
            Self::SpawnSubagent => spawn_subagent_schema(profile),
            Self::ReadSubagent | Self::StopSubagent => json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The session_id spawn_subagent answered with.",
                    },
                },
                "required": ["id"],
                "additionalProperties": false,
            }),
            Self::SendToSubagent => json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The session_id spawn_subagent answered with.",
                    },
                    "inactivity_timeout_seconds": inactivity_property(),
                    "message": {
                        "type": "string",
                        "description": "Everything the Subagent needs to know of what it is to \
                            do next.",
                    },
                    "summary": {
                        "type": "string",
                        "description": "A few words on what the message asks, for the row a \
                            resume adds to your Transcript; the message's first line stands \
                            in where none is given.",
                    },
                    "delivery": {
                        "type": "string",
                        "enum": SendArguments::DELIVERIES.map(|(spelled, _)| spelled),
                        "description": "How the message reaches a subagent still working: \
                            \"steer\" (the default) into the work under way, or \"queue\" \
                            behind it, to begin a new stretch of its own once that work \
                            settles. A settled subagent is resumed either way.",
                    },
                },
                "required": SendArguments::REQUIRED,
                "additionalProperties": false,
            }),
            // Neither is required, and the timeout's bounds are left to the
            // description: a timeout outside them is kept at the nearest,
            // never refused, which a schema bound would have a harness do.
            Self::WaitSubagents => json!({
                "type": "object",
                "properties": {
                    "ids": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "The session_ids of the Subagents to wait on, as \
                            spawn_subagent answered with them. Leave it out to wait on every \
                            Subagent you spawned that is working or has work you delegated \
                            still running.",
                    },
                    "timeout_seconds": {
                        "type": "number",
                        "description": "How long to wait at most, in seconds: 60 unless given, \
                            and never less than 10 nor more than 600.",
                    },
                },
                "additionalProperties": false,
            }),
            Self::MoveSession => session_moves::input_schema(profile.role()),
            Self::ReadVisualGuide => visual_guide::input_schema(profile),
            Self::PreviewVisual => visuals::input_schema(),
            Self::PublishVisual => visuals::publish_input_schema(),
            Self::ExportVisual => visuals::export_input_schema(),
            Self::ListSessions => session_listing::input_schema(),
            Self::ReadSession => session_reading::input_schema(),
            Self::SendPrompt => session_acts::send_prompt_schema(),
            Self::InterruptSession | Self::SettleSession | Self::UnsettleSession => {
                session_acts::session_schema()
            }
            Self::AnswerQuestionnaire => session_acts::answer_questionnaire_schema(),
            Self::ListWorkspaces => workspaces::list_workspaces_schema(profile),
            Self::SetWorkspaceDescription => workspaces::set_workspace_description_schema(),
            Self::CloneWorkspace => workspaces::clone_workspace_schema(),
            Self::ListSettings => settings::list_settings_schema(),
            Self::DescribeSetting => settings::describe_setting_schema(),
            Self::SetSetting => settings::set_setting_schema(),
            Self::StoreMemory => memories::store_memory_schema(),
            Self::SearchMemory => memories::search_memory_schema(),
            Self::RecallMemory | Self::ForgetMemory => memories::one_memory_schema(),
            Self::UpdateMemory => memories::update_memory_schema(),
            Self::Forge(tool) => tool.input_schema(profile),
        };
        let Value::Object(schema) = schema else {
            unreachable!("every input schema is a JSON object");
        };
        schema
    }

    /// What a Transcript may keep of the arguments a call of the Tool was
    /// made with: the arguments as they were, except `answer_questionnaire`'s,
    /// whose Answers — any of which may be secret, for all the call says — are
    /// withheld. A Setting's value is kept as it was: no Setting holds a
    /// secret. So is what a Memory Tool was called with, a stored or changed
    /// Memory's whole body among it: the Sidekick's own words, kept in the
    /// Sidekick's own Transcript.
    pub(super) fn recorded_arguments(self, arguments: &Value) -> Cow<'_, Value> {
        match self {
            Self::AnswerQuestionnaire => {
                Cow::Owned(session_acts::recorded_answer_arguments(arguments))
            }
            Self::PreviewVisual => Cow::Owned(visuals::recorded_preview_arguments(arguments)),
            Self::PublishVisual => Cow::Owned(visuals::recorded_publish_arguments(arguments)),
            Self::ExportVisual => Cow::Owned(visuals::recorded_export_arguments(arguments)),
            Self::ListProviders
            | Self::SpawnSubagent
            | Self::ReadSubagent
            | Self::SendToSubagent
            | Self::WaitSubagents
            | Self::StopSubagent
            | Self::MoveSession
            | Self::ReadVisualGuide
            | Self::ListSessions
            | Self::ReadSession
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::ListWorkspaces
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace
            | Self::ListRemotes
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SetSetting => Cow::Borrowed(arguments),
            Self::StoreMemory
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::UpdateMemory
            | Self::ForgetMemory
            | Self::Forge(_) => Cow::Borrowed(arguments),
        }
    }

    /// Whether the Tool only reads, changing nothing Shaman holds.
    pub(super) fn is_read_only(self) -> bool {
        match self {
            Self::ListProviders
            | Self::ReadSubagent
            | Self::WaitSubagents
            | Self::ListSessions
            | Self::ReadSession
            | Self::ListWorkspaces
            | Self::ListRemotes
            | Self::ListSettings
            | Self::DescribeSetting
            | Self::SearchMemory
            | Self::RecallMemory
            | Self::ReadVisualGuide
            | Self::PreviewVisual
            | Self::ExportVisual => true,
            Self::SpawnSubagent
            | Self::SendToSubagent
            | Self::StopSubagent
            | Self::MoveSession
            | Self::PublishVisual
            | Self::SendPrompt
            | Self::InterruptSession
            | Self::SettleSession
            | Self::UnsettleSession
            | Self::AnswerQuestionnaire
            | Self::SetWorkspaceDescription
            | Self::CloneWorkspace
            | Self::SetSetting
            | Self::StoreMemory
            | Self::UpdateMemory
            | Self::ForgetMemory => false,
            Self::Forge(tool) => tool.is_read_only(),
        }
    }

    /// Whether the Tool may undo or replace what was there, rather than only
    /// add to it.
    pub(super) const fn is_destructive(self) -> bool {
        match self {
            Self::StopSubagent
            | Self::InterruptSession
            | Self::SetWorkspaceDescription
            | Self::SetSetting
            | Self::UpdateMemory
            | Self::ForgetMemory => true,
            Self::Forge(tool) => tool.is_destructive(),
            _ => false,
        }
    }

    /// Whether calling the Tool twice alike leaves what calling it once does.
    pub(super) fn is_idempotent(self) -> bool {
        match self {
            Self::SpawnSubagent
            | Self::SendToSubagent
            | Self::SendPrompt
            | Self::AnswerQuestionnaire
            | Self::CloneWorkspace
            | Self::StoreMemory
            | Self::PreviewVisual
            | Self::PublishVisual => false,
            Self::Forge(tool) => tool.is_idempotent(),
            _ => true,
        }
    }

    /// Whether the Tool reaches anything beyond this machine's Shaman and
    /// those it is paired with: a Forge, or wherever a Repository is Cloned
    /// from.
    pub(super) const fn is_open_world(self) -> bool {
        match self {
            Self::CloneWorkspace => true,
            Self::Forge(tool) => tool.is_open_world(),
            _ => false,
        }
    }
}

/// `list_providers`' description as one caller reads it: what the call
/// takes and the shape of its answer are the caller's own, and what each
/// Provider is answered as is written once here.
macro_rules! list_providers_description {
    (takes: $takes:literal, answers: $answers:literal $(,)?) => {
        concat!(
            "List the Providers Shaman hosts, with the Models and Model Options each \
             offers, so you can choose where to delegate work. ",
            $takes,
            " Answers with JSON of the shape ",
            $answers,
            ", one entry per hosted Provider in Shaman's order.",
            " Each provider has \"id\"; \"name\"; \"enabled\" \
             (false when the user has turned the Provider off in Shaman); \"available\" (true \
             when it can be used now, false when it cannot, null when it is turned off and \
             so was never checked); \"reason\" and \"detail\" when \"available\" is false, \
             where reason is one of \"not_installed\", \"not_signed_in\", \
             \"incompatible_version\", \"catalog_failed\" or \"checking\" and detail says \
             what to tell the user; \"fix\" beside them for not_installed, not_signed_in and \
             incompatible_version, saying what the user does to fix it, such as a command \
             to run, for you to pass on; and \"models\", empty unless the Provider is \
             available. \
             Each model has \"id\", \"name\", \"description\", \"default\" (true for the \
             Model the Provider uses unless told otherwise) and \"options\". Each Model \
             Option has \"id\", \"name\" and \"type\": a \"select\" option has \"choices\" \
             (each with \"id\" and \"name\") and the \"default\" choice id; a \"toggle\" \
             option has a boolean \"default\". Only Models and choices that can be selected \
             are listed. Availability is as Shaman last found it; calling again does not \
             re-check a Provider.",
        )
    };
}

const LIST_PROVIDERS_DESCRIPTION: &str = list_providers_description!(
    takes: "Takes no arguments.",
    answers: "{\"providers\": [provider, ...]}",
);

/// `list_providers` as a caller reaching Remotes reads it: this server's
/// Providers, or a Remote's.
const LIST_PROVIDERS_ANYWHERE_DESCRIPTION: &str = list_providers_description!(
    takes: "Takes one optional argument, \"origin\": the name of a remote, as list_remotes \
        gives it, to list the providers that remote hosts instead, which a subagent \
        spawn_subagent spawns there with the same \"origin\" runs on; \"everywhere\" is \
        refused, since a subagent runs on one server. A remote this server is not paired \
        with, or one that does not answer, is refused saying so.",
    answers: "{\"providers\": [provider, ...], \"origin\": \"...\"}, \"origin\" naming the \
        remote listed and left out for this server",
);

/// `read_subagent`'s description, `$more` saying what a caller reaching
/// Remotes is answered besides.
macro_rules! read_subagent_description {
    ($($more:literal)?) => {
        concat!(
            "Read how a subagent spawned with spawn_subagent is doing — one you spawned, or \
             one a subagent beneath you spawned: whether it still works, how long it has \
             worked, and what it last wrote. While working, the effective \"inactivity_timeout_seconds\" \
             is null when off and \"progress\" gives the activity, command, \
             running and quiet times in milliseconds and recent output where available. Takes \"id\", the session_id spawn_subagent \
             answered with. Answers with JSON of the shape {\"session_id\": \"...\", \
             \"status\": \"...\", \"duration_ms\": ..., \"message\": ...}, describing \
             the subagent's latest stretch of work: \"status\" is \"working\" while it \
             works, and once it settles \"completed\", \"failed\" or \"stopped\"; \
             \"duration_ms\" is how long that stretch has worked so far, or worked in all \
             once settled, and null where Shaman never learned when it ended; and \
             \"message\" is the latest message the subagent wrote in that stretch, in full \
             — its final answer once settled — or null when it has written none. A \
             \"failed\" stretch also carries \"error\": what it failed with, as its \
             transcript says, where anything says why. \"still_running\", of the shape \
             {\"watches\": [\"...\", ...], \"subagents\": [{\"session_id\": \"...\", \
             \"name\": \"...\"}, ...], \"moving\": ..., \"queued_delegations\": ...}, says \
             what of the work you delegated still runs whatever \"status\" says: each watch \
             it left running, such as a background command, in its provider's own words; \
             each subagent it delegated to that still works; as \"moving\", whether it asked \
             to move its session, which wakes it there once the move applies; and, as \
             \"queued_delegations\", how many delegations you queued for it with \
             send_to_subagent wait to begin. While any of that runs, more of the work may \
             follow, and a report reaches you of each further stretch it wakes the \
             subagent into or a queued delegation begins. An id naming no subagent spawned with \
             spawn_subagent by you or by a subagent beneath you is refused.",
            $($more)?
        )
    };
}

const READ_SUBAGENT_DESCRIPTION: &str = read_subagent_description!();

/// `read_subagent` as a caller reaching Remotes reads it: a Subagent working
/// on one is named by its `origin` besides.
const READ_ANY_SUBAGENT_DESCRIPTION: &str = read_subagent_description!(
    " A subagent working on a remote is answered with \"origin\" besides, the name \
     of the remote it works on; its id alone names it to every tool here."
);

const SEND_TO_SUBAGENT_DESCRIPTION: &str = "\
Send more work to a Subagent spawned with spawn_subagent — by you, or by a \
Subagent beneath you. Takes \"id\", the session_id spawn_subagent answered \
with; \"message\", everything the Subagent needs to know of what it is to \
do next; \"summary\", a few words on what the message asks, for your own \
Transcript rather than the Subagent, which may be left out; and \"delivery\", \
how the message reaches a subagent still working: \"steer\", the default, or \
\"queue\". When the Subagent's work has settled, it is resumed on its own \
conversation, with everything it learned, whichever delivery you chose: the \
message begins a new stretch of its work, which stands as a new row in your \
Transcript leading into the same Session — reading the summary, or the \
message's first line where you gave none — and you are sent its Subagent \
Report when that stretch settles, as after a spawn. When it is still working \
on what it was delegated, a \"steer\" message steers that work and reaches it \
there; nothing new begins and no row is added — unless its Provider takes \
nothing into work under way, when the message is refused at once rather than \
held: send it again with \"delivery\": \"queue\", or once the subagent has \
settled, which its subagent report tells you. Work it took up of its own \
accord since it settled is stopped instead, and it is resumed with the \
message; so is one whose work ends as the message arrives, once that work has \
settled. A \"queue\" message to a subagent still working, on any provider, \
waits behind its current work instead, and the call answers at once: each \
queued delegation begins a new stretch of the subagent's work, with a row of \
its own, in the order they were sent, as the work ahead of it settles. The \
subagent report of the stretch ahead says a queued delegation begins next, \
and another report follows each queued stretch. Queued delegations that have \
not begun are dropped if the subagent is stopped, if the work ahead of them \
fails, if none can begin when their turn comes, or if Shaman restarts; a \
subagent report tells you of any dropped, unless your own stop_subagent, an \
interrupt of your own work, or a restart dropped them. Answers once the \
message has been delivered or queued, with JSON of the shape \
{\"session_id\": \"...\", \"delivered\": \"...\"}, where \"delivered\" is \
\"resumed\", \"steered\" or \"queued\". An id naming no \
Subagent spawned with spawn_subagent by you or by a Subagent beneath you is \
refused, as is an empty message. So is a resume that would pass the user's \
limit on how many Subagents spawned this way work at once beneath the \
top-level Session; it is never queued, and wait_subagents waits for one to \
settle. A message the Subagent is stopped before receiving is refused, saying \
so. A refused message reaches no one. Optionally give \"inactivity_timeout_seconds\" \
(at least 60). Give just that and \"id\" to restart the countdown without sending a \
message or resuming the subagent. This returns \"adjusted\": true.";

/// `wait_subagents`' description, `$more` saying what a caller reaching
/// Remotes is answered besides.
macro_rules! wait_subagents_description {
    ($($more:literal)?) => {
        concat!(
            "A notice can end a wait early with \"inactivity\" listing the notices, \
             \"settled\" empty and \"timed_out\" false. Work continues. \
             Wait until a subagent spawned with spawn_subagent settles with nothing more of \
             the work you delegated still running, when you must have its result before \
             your turn ends. When you have nothing left to do but wait, \
             end your turn instead: a Subagent's settling reaches you as a new message that \
             wakes you if your turn has ended. Takes \"ids\", the session_ids of the Subagents \
             to wait on — ones you spawned, or ones a Subagent beneath you spawned — and \
             \"timeout_seconds\", how long to wait at most: 60 unless you say, and never \
             less than 10 nor more than 600, a timeout outside those kept at the nearest. \
             Leave \"ids\" out to wait on every subagent you spawned with spawn_subagent \
             that is working or has work you delegated still running. A subagent counts as \
             settled only once its latest stretch has settled and nothing of the work you \
             delegated to it — a watch it left running, a subagent it delegated to, a move \
             of its session, a message you queued for it with send_to_subagent — may still \
             wake it into more of that work, so a watch that never ends keeps the wait \
             waiting until its timeout. \
             Answers as soon as any Subagent waited on has settled — at once, when one \
             already has — with JSON of the shape {\"settled\": [subagent, \
             ...], \"timed_out\": false, \"timeout_seconds\": ...}: one entry for every \
             Subagent waited on that has settled, each shaped as read_subagent answers, \
             {\"session_id\": \"...\", \"status\": \"...\", \"duration_ms\": ..., \
             \"message\": ..., \"still_running\": ...}, and the timeout the wait kept. When none settles in time it \
             answers {\"settled\": [], \"timed_out\": true, \"timeout_seconds\": ...}; call \
             it again to wait on. With nothing to wait on — no ids given and none of your \
             subagents working or with work still running — it answers at once, {\"settled\": [], \"timed_out\": \
             false, \"timeout_seconds\": ..., \"reason\": \"...\"}. A Subagent Report \
             still reaches you when a Subagent settles, whether or not a wait answered \
             with it. An id naming no Subagent spawned with spawn_subagent by you or by a \
             Subagent beneath you is refused.",
            $($more)?
        )
    };
}

const WAIT_SUBAGENTS_DESCRIPTION: &str = wait_subagents_description!();

/// `wait_subagents` as a caller reaching Remotes reads it: a settled
/// Subagent that worked on one is named by its `origin` besides.
const WAIT_ANY_SUBAGENTS_DESCRIPTION: &str = wait_subagents_description!(
    " A settled subagent that works on a remote is answered with \"origin\" besides, \
     the name of the remote it works on, as read_subagent answers it."
);

const STOP_SUBAGENT_DESCRIPTION: &str = "\
Stop a Subagent spawned with spawn_subagent — by you, or by a Subagent beneath \
you — while it works: it stops at once, along with anything it delegated in \
turn, asking no one. Takes \"id\", the Subagent's Session id as spawn_subagent \
answered with it. Answers with JSON of the shape {\"session_id\": \"...\", \
\"stopped\": true} when its own work was stopped, once its Provider has been \
told to stop; its row in your Transcript then settles as stopped. When its own \
work had already settled it answers {\"session_id\": \"...\", \
\"stopped\": false, \"reason\": \"...\"}, the reason saying what, if \
anything, the stop did instead — Subagents it delegated to that still worked, \
or Watches it left running, are stopped, and its row stays as it settled. An \
id that names no Subagent spawned through the Broker beneath you is refused.";

/// One call of a Tool: who is calling — the Session its token names, or the
/// native Subagent's the call named more exactly — the arguments as the Agent
/// sent them, and where the call may report progress while it runs, when its
/// caller asked to hear of it.
pub(super) struct ToolCall {
    pub(super) caller: BrokerCaller,
    /// What the caller is offered as this call is made.
    pub(super) profile: BrokerProfile,
    pub(super) arguments: Map<String, Value>,
    pub(super) progress: Option<ProgressReporter>,
}

/// How far a Tool call that runs long has come, reported while it runs so
/// the harness waiting on it keeps its idle window open (ADR 0034): the
/// progress so far, out of the total it may reach, and a line saying what it
/// is doing.
pub(super) struct ToolProgress {
    pub(super) progress: f64,
    pub(super) total: f64,
    pub(super) message: String,
}

/// Where a Tool call reports its progress: the transport it came in by,
/// which knows how.
pub(super) type ProgressReporter =
    Box<dyn Fn(ToolProgress) -> BoxFuture<'static, ()> + Send + Sync>;

/// One additional MCP content item returned beside structured JSON in a Broker
/// Tool's answer (for example, labelled screenshots or payload-omission notes
/// from `preview_visual`).
#[derive(Debug)]
pub(super) enum ToolContent {
    Text(String),
    Image {
        base64_data: String,
        mime_type: &'static str,
    },
}

/// The answer returned by a Broker Tool call: always carries structured JSON,
/// and may carry additional MCP text and image content blocks (for example,
/// labelled PNG screenshots from `preview_visual`).
#[derive(Debug)]
pub(super) struct ToolAnswer {
    pub(super) structured: Value,
    pub(super) extras: Vec<ToolContent>,
}

impl ToolAnswer {
    pub(super) fn structured(structured: Value) -> Self {
        Self {
            structured,
            extras: Vec::new(),
        }
    }

    pub(super) fn with_extras(structured: Value, extras: Vec<ToolContent>) -> Self {
        Self { structured, extras }
    }
}

/// Why a Tool refused a call, in words the calling Agent reads.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct ToolRefusal(String);

impl std::fmt::Display for ToolRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl ToolRefusal {
    fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

/// The Server-side services the Broker's Tools answer from.
#[derive(Clone)]
pub(crate) struct BrokerTools {
    model_catalog: ModelCatalogService,
    providers: ProviderOrchestrator,
    sessions: SessionStore,
    /// The acts on Sessions a Sidekick performs, each the very operation a
    /// Client's request performs.
    operations: SessionOperations,
    /// Read at each listing of Sessions, for the auto-settle Setting the
    /// user's own listing reads, and by the Settings Tools for the settings in
    /// force.
    settings: watch::Receiver<SettingsSnapshot>,
    /// The moment a listing of Sessions reads auto-settle against.
    clock: ServerClock,
    wait: WaitTimings,
    placed_within: Duration,
    /// What a caller's reach of a Forge is read from at every request, and
    /// what the Tools reaching one answer from; neither for a Server built
    /// without one, whose callers then reach none.
    standing: Option<ForgeStanding>,
    forge: Option<forge::ForgeServices>,
    visual_previews: Option<crate::visual_preview::VisualPreviewService>,
    visual_preview_progress_interval: Duration,
}

impl BrokerTools {
    pub(crate) fn new(
        model_catalog: ModelCatalogService,
        providers: ProviderOrchestrator,
        sessions: SessionStore,
        operations: SessionOperations,
        settings: watch::Receiver<SettingsSnapshot>,
    ) -> Self {
        Self {
            model_catalog,
            providers,
            sessions,
            operations,
            settings,
            clock: ServerClock::default(),
            wait: WaitTimings::default(),
            placed_within: PLACED_WITHIN,
            standing: None,
            forge: None,
            visual_previews: None,
            visual_preview_progress_interval:
                crate::visual_preview::DEFAULT_PREVIEW_PROGRESS_INTERVAL,
        }
    }

    /// Serves isolated HTML visual previews through `visual_previews`.
    pub(crate) fn with_visual_previews(
        mut self,
        visual_previews: crate::visual_preview::VisualPreviewService,
    ) -> Self {
        self.visual_previews = Some(visual_previews);
        self
    }

    /// Sets the periodic MCP progress heartbeat interval used while
    /// `preview_visual` prepares the managed preview browser.
    pub(crate) fn with_visual_preview_progress_interval(mut self, interval: Duration) -> Self {
        self.visual_preview_progress_interval = interval;
        self
    }

    /// Offers the Tools reaching a Forge to whom `standing` finds may have
    /// them, answered from `pull_requests` and `issues`, pull requests being
    /// opened by `git_actions`.
    pub(crate) fn with_forge(
        mut self,
        standing: ForgeStanding,
        pull_requests: PullRequests,
        git_actions: GitActions,
        issues: IssueTrackers,
    ) -> Self {
        self.standing = Some(standing);
        self.forge = Some(forge::ForgeServices {
            pull_requests,
            git_actions,
            issues,
        });
        self
    }

    /// Reads the moment a listing of Sessions settles them against from
    /// `clock` rather than the real one.
    pub(crate) fn with_clock(mut self, clock: ServerClock) -> Self {
        self.clock = clock;
        self
    }

    /// Who a call presenting `caller`'s token is made for, as the call `names`
    /// whoever made it and its Provider's `calls` say, read against the Sessions
    /// the Tools act on; see [`BrokerCaller::made_by`].
    pub(super) async fn attribute(
        &self,
        caller: BrokerCaller,
        names: &CallNames,
        calls: &BrokerCalls,
    ) -> BrokerCaller {
        caller
            .made_by(names, calls, &self.sessions, self.placed_within)
            .await
    }

    /// Waits no longer than `within` for a Provider to say who made a call.
    pub(crate) fn placing_calls_within(mut self, within: Duration) -> Self {
        self.placed_within = within;
        self
    }

    /// What `caller` is offered now: what it is to the Broker, read against
    /// the Settings, the Forge Hosts and its own Session as they stand at
    /// this moment.
    pub(super) async fn profile(&self, caller: BrokerCaller) -> BrokerProfile {
        let profile = BrokerProfile::reading(
            caller.session_id(),
            caller.role(),
            &self.settings,
            self.standing.as_ref(),
        )
        .await;
        if caller.unplaced().is_some() {
            profile.of_a_native_subagent()
        } else {
            profile
        }
    }

    /// Why `caller` is offered nothing that changes its Workspace's
    /// repositories, where that is only that its remotes were changed.
    pub(super) async fn remotes_moved(
        &self,
        caller: BrokerCaller,
        profile: BrokerProfile,
    ) -> Option<String> {
        let forge = profile.forge();
        // Whatever else keeps it from them is what it is to be told.
        if forge.pinned
            || forge.read_only
            || forge.held_to.is_some()
            || matches!(forge.writes, BrokerForgeWrites::ReadOnly)
            || profile.role() == BrokerRole::Sidekick
        {
            return None;
        }
        self.standing
            .as_ref()?
            .remotes_moved(caller.session_id())
            .await
    }

    /// Keeps `wait_subagents`' clock by `timings` rather than real seconds.
    pub(crate) fn with_wait_timings(mut self, timings: WaitTimings) -> Self {
        self.wait = timings;
        self
    }

    /// Answers one call of `tool` with the JSON its description promises,
    /// having held a Sidekick to what it may do while a Peer it has taken
    /// words of is held to a Posture Ceiling, before anything is asked of
    /// anyone (see [`held_sidekicks`]).
    pub(super) async fn call(
        &self,
        tool: BrokerTool,
        call: ToolCall,
    ) -> Result<ToolAnswer, ToolRefusal> {
        tracing::debug!(
            tool = tool.name(),
            session_id = %call.caller.session_id(),
            "Broker Tool called"
        );
        match (tool, self.held_call(tool, &call).await?) {
            (tool, HeldCall::AsAsked) => self.answer(tool, call).await,
            (BrokerTool::ListSessions, HeldCall::ListingThisServerAlone(limit)) => self
                .list_sessions(&call, Some(limit))
                .await
                .map(ToolAnswer::structured),
            // A listing that cannot be narrowed so is refused its Remotes.
            (_, HeldCall::ListingThisServerAlone(limit)) => {
                Err(ToolRefusal::new(limit.refuses_a_remote()))
            }
        }
    }

    /// Answers a call nothing holds back, as it was asked.
    async fn answer(&self, tool: BrokerTool, call: ToolCall) -> Result<ToolAnswer, ToolRefusal> {
        if tool == BrokerTool::PreviewVisual {
            return self.preview_visual(call).await;
        }
        self.answer_structured(tool, call)
            .await
            .map(ToolAnswer::structured)
    }

    async fn answer_structured(
        &self,
        tool: BrokerTool,
        call: ToolCall,
    ) -> Result<Value, ToolRefusal> {
        match tool {
            BrokerTool::ReadVisualGuide => self.read_visual_guide(&call),
            BrokerTool::PreviewVisual => unreachable!("handled in answer()"),
            BrokerTool::PublishVisual => self.publish_visual(call).await,
            BrokerTool::ExportVisual => self.export_visual(call).await,
            BrokerTool::ListProviders => self.list_providers(&call).await,
            BrokerTool::SpawnSubagent => self.spawn_subagent(call).await,
            BrokerTool::ReadSubagent => self.read_subagent(call).await,
            BrokerTool::SendToSubagent => {
                let caller = call.caller.delegates_as();
                if !call.arguments.contains_key("message")
                    && let Some(interval) = inactivity_interval(&call.arguments)?
                {
                    let id = named_subagent(
                        tool,
                        &call.arguments,
                        &["id", "inactivity_timeout_seconds"],
                    )?;
                    match self.operations.remote_subagent(caller, id).await {
                        Some(target) => target.map(|_| ()),
                        None => self.sessions.reach_brokered_subagent(caller, id),
                    }
                    .map_err(|e| unreachable_refusal(tool, e, id))?;
                    if !self.sessions.adjust_interval(caller, id, interval) {
                        return Err(ToolRefusal::new(
                            "You can adjust only an active delegation while inactivity notices are enabled.",
                        ));
                    }
                    return Ok(
                        json!({"session_id":id,"adjusted":true,"inactivity_timeout_seconds":interval}),
                    );
                }
                let send = SendArguments::read(&call.arguments)?;
                if let Some(target) = self
                    .operations
                    .remote_subagent(call.caller.delegates_as(), send.id)
                    .await
                {
                    return self.send_to_remote_subagent(&call, send, target).await;
                }
                let delivered = self
                    .providers
                    .send_to_brokered_subagent(
                        call.caller.delegates_as(),
                        send.id,
                        &send.message,
                        send.summary.as_deref(),
                        send.delivery,
                        send.inactivity_timeout_seconds
                            .map(crate::sessions::DelegationSupervision::Interval),
                    )
                    .await
                    .map_err(|refusal| send_refusal(refusal, send.id))?;
                Ok(serde_json::to_value(SendAnswer {
                    session_id: send.id,
                    delivered: Delivered::from(delivered),
                })
                .expect("a send's answer always serializes"))
            }
            BrokerTool::WaitSubagents => self.wait_subagents(call).await,
            BrokerTool::StopSubagent => {
                let subagent =
                    named_subagent(BrokerTool::StopSubagent, &call.arguments, &STOP_TAKES)?;
                if let Some(target) = self
                    .operations
                    .remote_subagent(call.caller.delegates_as(), subagent)
                    .await
                {
                    let target = target.map_err(|error| {
                        unreachable_refusal(BrokerTool::StopSubagent, error, subagent)
                    })?;
                    let stop = self
                        .operations
                        .stop_remote_subagent(&target)
                        .await
                        .map_err(origins::remote_act_refusal)?;
                    return Ok(stop_answer(
                        subagent,
                        match stop {
                            RemoteStopOutcome::Stopped => BrokeredStop::StoppedWork,
                            RemoteStopOutcome::NothingRunning => BrokeredStop::NothingRunning,
                        },
                    ));
                }
                let stop = self
                    .providers
                    .stop_brokered_subagent(call.caller.delegates_as(), subagent)
                    .await
                    .map_err(ToolRefusal)?;
                // What it delegated to Remotes stops with it, there (ADR-0095).
                let stopped_remotes = self.operations.interrupt_remote_beneath(subagent);
                Ok(stop_answer(
                    subagent,
                    match stop {
                        BrokeredStop::NothingRunning if stopped_remotes => {
                            BrokeredStop::StoppedDelegatedWork
                        }
                        stop => stop,
                    },
                ))
            }
            BrokerTool::MoveSession => self.move_session(call).await,
            BrokerTool::ListSessions => self.list_sessions(&call, None).await,
            BrokerTool::ReadSession => self.read_session(call).await,
            BrokerTool::SendPrompt => self.send_prompt(call).await,
            BrokerTool::InterruptSession => self.interrupt_session(call).await,
            BrokerTool::SettleSession => self.settle_session(tool, call, true).await,
            BrokerTool::UnsettleSession => self.settle_session(tool, call, false).await,
            BrokerTool::AnswerQuestionnaire => self.answer_questionnaire(call).await,
            BrokerTool::ListWorkspaces => self.list_workspaces(&call).await,
            BrokerTool::SetWorkspaceDescription => self.set_workspace_description(&call).await,
            BrokerTool::CloneWorkspace => self.clone_workspace(&call).await,
            BrokerTool::ListRemotes => self.list_remotes(&call).await,
            BrokerTool::ListSettings => self.list_settings(&call),
            BrokerTool::DescribeSetting => self.describe_setting(&call),
            BrokerTool::SetSetting => self.set_setting(&call).await,
            BrokerTool::StoreMemory => self.store_memory(&call).await,
            BrokerTool::SearchMemory => self.search_memory(&call).await,
            BrokerTool::RecallMemory => self.recall_memory(&call).await,
            BrokerTool::UpdateMemory => self.update_memory(&call).await,
            BrokerTool::ForgetMemory => self.forget_memory(&call).await,
            // Boxed, since each reads and writes a Forge in turn and all of
            // them together are more than one call's future should hold.
            BrokerTool::Forge(tool) => Box::pin(self.forge_tool(tool, call)).await,
        }
    }

    /// Answers `list_sessions`: the Sessions at the Origins the call ranges
    /// over, or this server's alone, saying why, where the caller is held to
    /// `limit`.
    async fn list_sessions(
        &self,
        call: &ToolCall,
        limit: Option<SidekickLimit>,
    ) -> Result<Value, ToolRefusal> {
        let mut arguments = session_listing::ListArguments::read(&call.arguments)?;
        if let Some(limit) = limit {
            arguments.leave_remotes_out(limit.leaves_remotes_out());
        }
        let gathered = self
            .operations
            .sessions_in(arguments.origins())
            .await
            .map_err(|refusal| origins::origin_refusal(refusal, "Its Sessions were not listed."))?;
        let auto_settle = self.settings.borrow().settings.sidebar.auto_settle;
        let listing = session_listing::listing(gathered, &arguments, auto_settle, self.clock.now());
        Ok(serde_json::to_value(listing).expect("a listing of Sessions always serializes"))
    }

    /// Answers `list_providers`: the Providers this server hosts, or — for a
    /// caller reaching Remotes whose `origin` names one — that Remote's, as
    /// its own Landing offers them.
    async fn list_providers(&self, call: &ToolCall) -> Result<Value, ToolRefusal> {
        let tool = BrokerTool::ListProviders;
        if !tool.takes_origin_from(call.profile) {
            takes_no_arguments(tool, &call.arguments)?;
        }
        takes_only(tool, &call.arguments, &["origin"])?;
        let (catalog, origin) = match origins::origin(tool, &call.arguments)? {
            Outlook::Local => (self.model_catalog.known().await, None),
            Outlook::Remote(name) => (
                self.operations
                    .remote_model_catalog(&name)
                    .await
                    .map_err(|refusal| {
                        origins::origin_refusal(refusal, "Its providers were not listed.")
                    })?,
                Some(name),
            ),
        };
        Ok(serde_json::to_value(ProviderListing {
            origin,
            ..provider_listing(catalog)
        })
        .expect("a provider listing always serializes"))
    }

    /// Answers `read_subagent`: how the brokered Subagent the call names
    /// stands, read for the calling Agent, which may read only the brokered
    /// Subagents beneath it.
    async fn read_subagent(&self, call: ToolCall) -> Result<Value, ToolRefusal> {
        let subagent = named_subagent(BrokerTool::ReadSubagent, &call.arguments, &["id"])?;
        let caller = call.caller.delegates_as();
        let mut readout =
            if let Some(reading) = self.operations.read_remote_subagent(caller, subagent).await {
                SubagentReadout::from(reading.map_err(|error| {
                    unreachable_refusal(BrokerTool::ReadSubagent, error, subagent)
                })?)
            } else {
                SubagentReadout::from(
                    self.sessions
                        .read_brokered_subagent(caller, subagent)
                        .map_err(|error| {
                            unreachable_refusal(BrokerTool::ReadSubagent, error, subagent)
                        })?,
                )
            };
        if readout.status == SubagentStatus::Working {
            readout.supervision = Some(self.sessions.supervision_reading(caller, subagent));
        }
        Ok(serde_json::to_value(readout).expect("a subagent reading always serializes"))
    }

    /// Answers `wait_subagents`: blocks until a Subagent waited on settles
    /// with nothing more owed of its work, or the kept timeout passes,
    /// reporting progress meanwhile where the call asked to hear of it. A
    /// call naming no Subagent waits on the brokered Subagents the caller
    /// spawned of whose work more is owed — its own delegations, whose
    /// Reports reach it — and one finding none answers at once.
    async fn wait_subagents(&self, call: ToolCall) -> Result<Value, ToolRefusal> {
        let tool = BrokerTool::WaitSubagents;
        let arguments = WaitArguments::read(&call.arguments)?;
        let caller = call.caller.delegates_as();
        // Subagents on Remotes recorded before this Server started are
        // waited on once they are taken up again.
        self.operations.remote_subagents_taken_up().await;
        let waited_on = match arguments.ids {
            Some(ids) => ids,
            None => {
                let mut owing = self
                    .sessions
                    .owing_brokered_children(caller)
                    .map_err(|error| unreachable_refusal(tool, error, caller))?;
                owing.extend(self.sessions.owing_remote_children(caller));
                owing
            }
        };
        if waited_on.is_empty() {
            return Ok(json!({
                "settled": [],
                "timed_out": false,
                "timeout_seconds": arguments.timeout_seconds,
                "reason": "None of the Subagents you spawned with spawn_subagent is working or \
                    has work you delegated still running, so there was nothing to wait on.",
            }));
        }
        let outcome = wait::until_one_settles(
            &self.sessions,
            self.wait,
            caller,
            &waited_on,
            arguments.timeout_seconds,
            call.progress.as_ref(),
        )
        .await
        .map_err(|unreachable| {
            unreachable_refusal(tool, unreachable.error, unreachable.subagent)
        })?;
        let (settled, timed_out, unreachable) = match outcome {
            WaitOutcome::Inactivity(notices) => {
                return Ok(json!({
                    "settled": [], "timed_out": false, "inactivity": notices.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    "timeout_seconds": arguments.timeout_seconds,
                }));
            }
            WaitOutcome::Settled(readings) => (
                readings
                    .into_iter()
                    .map(|waited| match waited {
                        wait::Waited::Local(reading) => SubagentReadout::from(reading),
                        wait::Waited::Remote(reading) => SubagentReadout::from(reading),
                    })
                    .collect::<Vec<_>>(),
                false,
                Vec::new(),
            ),
            WaitOutcome::TimedOut { unreachable } => (Vec::new(), true, unreachable),
        };
        let mut answer = json!({
            "settled": settled,
            "timed_out": timed_out,
            "timeout_seconds": arguments.timeout_seconds,
        });
        // The Subagents waited on whose Remotes did not answer as the wait
        // ran out, which are still read as they last stood (ADR-0095).
        if !unreachable.is_empty() {
            answer["unreachable"] = json!(unreachable);
        }
        Ok(answer)
    }
}

impl BrokerTools {
    /// Answers `send_to_subagent` naming the remote brokered Subagent
    /// `target`: its Remote is sent the message, delivered as `send` asks.
    async fn send_to_remote_subagent(
        &self,
        call: &ToolCall,
        send: SendArguments,
        target: Result<RemoteTarget, BrokeredReadError>,
    ) -> Result<Value, ToolRefusal> {
        let target = target
            .map_err(|error| unreachable_refusal(BrokerTool::SendToSubagent, error, send.id))?;
        if send.message.trim().is_empty() {
            return Err(ToolRefusal::new(EMPTY_MESSAGE));
        }
        let description = send
            .summary
            .clone()
            .filter(|summary| !summary.trim().is_empty())
            .or_else(|| first_line(&send.message))
            .unwrap_or_default();
        let delivery = match send.delivery {
            DeliveryMode::Steer => BrokeredDelegationDelivery::Steer,
            DeliveryMode::Queue => BrokeredDelegationDelivery::Queue,
        };
        let delivered = self
            .operations
            .send_to_remote_subagent(
                call.caller.delegates_as(),
                &target,
                &send.message,
                description,
                delivery,
                send.inactivity_timeout_seconds,
            )
            .await
            .map_err(|refusal| remote_send_refusal(&target, refusal))?;
        let delivered = match delivered {
            BrokeredDelegationOutcome::Steered => Delivered::Steered,
            BrokeredDelegationOutcome::Queued => Delivered::Queued,
            BrokeredDelegationOutcome::Resumed | BrokeredDelegationOutcome::Unknown => {
                Delivered::Resumed
            }
        };
        Ok(serde_json::to_value(SendAnswer {
            session_id: send.id,
            delivered,
        })
        .expect("a send's answer always serializes"))
    }
}

/// What a `send_to_subagent` to the remote brokered Subagent `target` that
/// was refused tells the Agent that sent it.
fn remote_send_refusal(target: &RemoteTarget, refusal: RemoteSendRefusal) -> ToolRefusal {
    match refusal {
        RemoteSendRefusal::Capped(cap) => cap_refusal(cap, "the Subagent was not resumed"),
        RemoteSendRefusal::Refused(reason) => ToolRefusal(reason),
        RemoteSendRefusal::Origin(OriginRefusal::UnknownRemote(name)) => {
            ToolRefusal::new(origins::unknown_remote(&name))
        }
        RemoteSendRefusal::Origin(OriginRefusal::Silent(silent)) => ToolRefusal::new(format!(
            "{silent} It may or may not have reached the subagent: once the remote `{}` answers \
             again, call read_subagent with its id, {}, to find out before sending it again.",
            target.remote_name, target.session_id
        )),
    }
}

/// What the delegating Agent on a Peer spawning a remote brokered Subagent
/// here is told of its spawn, refused as this Server's own Broker refuses
/// one of its own (ADR-0095).
pub(crate) fn refused_spawn_words(refusal: BrokeredSpawnRefusal) -> String {
    spawn_refusal(refusal).0
}

/// What a refused spawn tells the delegating Agent. A cap is named with the
/// Setting that pins it and what the Agent may do instead, so it waits or
/// reconsiders rather than believing work has begun.
fn spawn_refusal(refusal: BrokeredSpawnRefusal) -> ToolRefusal {
    match refusal {
        BrokeredSpawnRefusal::Refused(reason) => ToolRefusal(reason),
        BrokeredSpawnRefusal::Capped(cap) => cap_refusal(cap, "nothing was spawned"),
    }
}

/// What a delegating Agent is told of `cap`, which kept what it asked for
/// from happening — `not_done` says what did not — naming the Setting that
/// pins the cap and what the Agent may do instead.
fn cap_refusal(cap: BrokeredSpawnCap, not_done: &str) -> ToolRefusal {
    match cap {
        BrokeredSpawnCap::Depth { max_depth, depth } => ToolRefusal(format!(
            "Shaman's Broker lets Subagents stand at most {max_depth} {sessions} deep, counting the \
             top-level Session as the first (`broker.maxDepth`), and one spawned here would stand \
             {depth} deep, so {not_done}. Do this work yourself, or ask the user to raise the \
             Setting.",
            sessions = if max_depth == 1 {
                "Session"
            } else {
                "Sessions"
            },
        )),
        BrokeredSpawnCap::Concurrency {
            max_concurrent_subagents,
            working,
        } => ToolRefusal(format!(
            "Shaman's Broker lets at most {max_concurrent_subagents} brokered {subagents} work at \
             once beneath a top-level Session (`broker.maxConcurrentSubagents`), and {working} \
             {are} working now, so {not_done}. Call wait_subagents to wait for one to settle, or \
             ask the user to raise the Setting.",
            subagents = if max_concurrent_subagents == 1 {
                "Subagent"
            } else {
                "Subagents"
            },
            are = if working == 1 { "is" } else { "are" },
        )),
    }
}

/// What a refused `send_to_subagent` tells the Agent that sent to
/// `subagent`: nothing it sent reached the Subagent, and why.
fn send_refusal(refusal: BrokeredSendRefusal, subagent: SessionId) -> ToolRefusal {
    match refusal {
        BrokeredSendRefusal::Unreachable(error) => {
            unreachable_refusal(BrokerTool::SendToSubagent, error, subagent)
        }
        BrokeredSendRefusal::Capped(cap) => cap_refusal(cap, "the Subagent was not resumed"),
        BrokeredSendRefusal::EmptyMessage => ToolRefusal::new(EMPTY_MESSAGE),
        BrokeredSendRefusal::Refused(reason) => ToolRefusal(reason),
    }
}

/// The brokered Subagent a call names by its `id` argument — the Session id
/// `spawn_subagent` answered with — having refused any argument `tool` does
/// not take, as `takes` lists them.
fn named_subagent(
    tool: BrokerTool,
    arguments: &Map<String, Value>,
    takes: &[&str],
) -> Result<SessionId, ToolRefusal> {
    let name = tool.name();
    takes_only(tool, arguments, takes)?;
    match arguments.get("id") {
        None | Some(Value::Null) => Err(ToolRefusal::new(format!(
            "{name} needs `id`, the session_id spawn_subagent answered with."
        ))),
        Some(id) => serde_json::from_value(id.clone()).map_err(|_| {
            ToolRefusal::new(format!(
                "{name}'s `id` must be the session_id spawn_subagent answered with; {id} is \
                 not one."
            ))
        }),
    }
}

/// Refuses a call of `tool` naming any argument it does not take, saying
/// which it does take, as `takes` lists them.
fn takes_only(
    tool: BrokerTool,
    arguments: &Map<String, Value>,
    takes: &[&str],
) -> Result<(), ToolRefusal> {
    match arguments
        .keys()
        .find(|argument| !takes.contains(&argument.as_str()))
    {
        None => Ok(()),
        Some(unknown) => Err(ToolRefusal::new(format!(
            "{} takes no argument `{unknown}`; it takes {}.",
            tool.name(),
            listed(takes.iter().copied())
        ))),
    }
}

/// `tool`'s name as a refusal names one of its arguments by it:
/// `list_sessions'`, `search_memory's`.
fn possessive(tool: BrokerTool) -> String {
    let name = tool.name();
    if name.ends_with('s') {
        format!("{name}'")
    } else {
        format!("{name}'s")
    }
}

/// How many rows a call of `tool` asks for by its `limit`: any whole number
/// from 1 up, or `default` where it names none. A number past what a `usize`
/// holds asks for every row there is, and is kept at the most one holds:
/// a limit only bounds what is answered, and nothing is set aside for rows
/// before they are found.
fn limit_argument(
    tool: BrokerTool,
    arguments: &Map<String, Value>,
    default: usize,
) -> Result<usize, ToolRefusal> {
    match arguments.get("limit") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(number)) => match number.as_u64() {
            Some(rows) if rows > 0 => Ok(usize::try_from(rows).unwrap_or(usize::MAX)),
            _ if number.is_u64() || number.is_i64() => Err(ToolRefusal::new(format!(
                "{} `limit` must be a whole number of rows, at least 1; {number} asks for none. \
                 Leave it out for {default}.",
                possessive(tool)
            ))),
            _ => Err(limit_refusal(tool)),
        },
        Some(_) => Err(limit_refusal(tool)),
    }
}

fn limit_refusal(tool: BrokerTool) -> ToolRefusal {
    ToolRefusal::new(format!(
        "{} `limit` must be a whole number of rows, at least 1.",
        possessive(tool)
    ))
}

/// How much of a value a refusal repeats back before it cuts it short.
const ECHOED_CHARS: usize = 40;

/// The moment a call of `tool` gives as `argument`: an RFC 3339 moment, or a
/// day, which stands for its first moment in UTC, as
/// [`session_listing::moment`] reads them; `None` where it gives none, or
/// text with nothing in it.
fn moment_argument(
    tool: BrokerTool,
    arguments: &Map<String, Value>,
    argument: &str,
) -> Result<Option<crate::protocol::SessionTimestamp>, ToolRefusal> {
    match arguments.get(argument) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(spelled)) if spelled.trim().is_empty() => Ok(None),
        Some(Value::String(spelled)) => session_listing::moment(spelled.trim())
            .map(Some)
            .ok_or_else(|| {
                let echoed = if spelled.chars().count() > ECHOED_CHARS {
                    format!(
                        "{}…",
                        spelled.chars().take(ECHOED_CHARS).collect::<String>()
                    )
                } else {
                    spelled.clone()
                };
                ToolRefusal::new(format!(
                    "{} `{argument}` must be an RFC 3339 moment, such as 2026-10-01T09:30:00Z, \
                     or a day, such as 2026-10-01; `{echoed}` is neither.",
                    possessive(tool)
                ))
            }),
        Some(_) => Err(ToolRefusal::new(format!(
            "{} `{argument}` must be a string.",
            possessive(tool)
        ))),
    }
}

/// Why `tool` could not reach `subagent` for the calling Agent, in words that
/// Agent reads.
fn unreachable_refusal(
    tool: BrokerTool,
    error: BrokeredReadError,
    subagent: SessionId,
) -> ToolRefusal {
    let reaches_only = match tool {
        BrokerTool::ReadSubagent => "read_subagent reads only those".to_owned(),
        BrokerTool::SendToSubagent => "send_to_subagent sends only to those".to_owned(),
        BrokerTool::WaitSubagents => "wait_subagents waits only on those".to_owned(),
        other => format!("{} takes only those", other.name()),
    };
    ToolRefusal::new(match error {
        BrokeredReadError::CallerNotFound => {
            "The Session calling the Broker no longer exists on this Shaman server.".to_owned()
        }
        BrokeredReadError::NoSuchSession => format!(
            "Shaman holds no Session `{subagent}`; pass the session_id spawn_subagent answered with."
        ),
        BrokeredReadError::RemoteEnded => format!(
            "`{subagent}` worked on a remote that holds it no longer, or whose pairing with this \
             Shaman server has ended, so Shaman can no longer reach it; {reaches_only} it can \
             reach."
        ),
        BrokeredReadError::NotBrokeredBeneathCaller => format!(
            "`{subagent}` is not a Subagent spawned with spawn_subagent by you or by a Subagent \
             beneath you; {reaches_only}."
        ),
    })
}

/// What `read_subagent` answers.
#[derive(Debug, Serialize)]
struct SubagentReadout {
    #[serde(flatten)]
    supervision: Option<crate::sessions::SupervisionReading>,
    session_id: SessionId,
    /// The Remote the Subagent works on, and nothing for one on this server,
    /// which is every Subagent a reading here reads.
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    status: SubagentStatus,
    duration_ms: Option<u64>,
    message: Option<String>,
    /// What a failed stretch failed with; left out of every other reading,
    /// and of a failure nothing explained.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// What of the work delegated to it still runs, whatever `status` says.
    still_running: StillRunningReadout,
}

/// What of a Subagent's delegated work still runs, as `read_subagent`'s
/// description spells it.
#[derive(Debug, Serialize)]
struct StillRunningReadout {
    /// What each live Watch is doing, in its Provider's own words.
    watches: Vec<String>,
    subagents: Vec<RunningSubagent>,
    /// Whether it asked to move its Session, which wakes it there once the
    /// move applies.
    moving: bool,
    /// How many queued delegations wait to begin stretches of their own.
    queued_delegations: usize,
}

/// A Subagent a Subagent delegated to that still works.
#[derive(Debug, Serialize)]
struct RunningSubagent {
    session_id: SessionId,
    name: String,
}

impl From<StillRunning> for StillRunningReadout {
    fn from(running: StillRunning) -> Self {
        Self {
            watches: running.watches,
            subagents: running
                .subagents
                .into_iter()
                .map(|(session_id, name)| RunningSubagent { session_id, name })
                .collect(),
            moving: running.moving,
            queued_delegations: running.queued_delegations,
        }
    }
}

impl From<RemoteSubagentReading> for SubagentReadout {
    fn from(reading: RemoteSubagentReading) -> Self {
        let still_running = reading.still_running().into();
        let remote = reading.reading;
        Self {
            supervision: None,
            session_id: reading.session_id,
            origin: Some(reading.remote_name),
            status: match remote.status {
                crate::protocol::BrokeredSubagentStatus::Working => SubagentStatus::Working,
                crate::protocol::BrokeredSubagentStatus::Completed => SubagentStatus::Completed,
                crate::protocol::BrokeredSubagentStatus::Stopped => SubagentStatus::Stopped,
                crate::protocol::BrokeredSubagentStatus::Failed
                | crate::protocol::BrokeredSubagentStatus::Unknown => SubagentStatus::Failed,
            },
            duration_ms: remote.duration_ms,
            message: remote.message,
            error: remote.error,
            still_running,
        }
    }
}

impl From<BrokeredSubagentReading> for SubagentReadout {
    fn from(reading: BrokeredSubagentReading) -> Self {
        Self {
            supervision: None,
            session_id: reading.session_id,
            origin: None,
            status: SubagentStatus::from(reading.status),
            duration_ms: reading.duration_ms,
            message: reading.message,
            error: reading.error,
            still_running: reading.still_running.into(),
        }
    }
}

/// How a Subagent's latest stretch of work stands, spelled as
/// `read_subagent`'s description spells it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SubagentStatus {
    Working,
    Completed,
    Failed,
    /// Interrupted: stopped rather than finishing or failing.
    Stopped,
}

impl From<TurnStatus> for SubagentStatus {
    fn from(status: TurnStatus) -> Self {
        match status {
            TurnStatus::Active => Self::Working,
            TurnStatus::Completed => Self::Completed,
            TurnStatus::Failed => Self::Failed,
            TurnStatus::Interrupted => Self::Stopped,
            // A status only a newer Server knows says nothing finished.
            TurnStatus::Unknown => Self::Working,
        }
    }
}

/// What `stop_subagent` answers for `subagent`: `stopped` only where its work
/// was stopped, and otherwise the reason, saying what the stop did instead.
fn stop_answer(subagent: SessionId, stop: BrokeredStop) -> Value {
    let reason = match stop {
        BrokeredStop::StoppedWork => {
            return json!({ "session_id": subagent, "stopped": true });
        }
        BrokeredStop::StoppedDelegatedWork => {
            "The Subagent's own work had already settled, and its row stays as it settled. The \
             Subagents it delegated to, which were still working, were stopped."
        }
        BrokeredStop::StoppedWatches => {
            "The Subagent was not working: its latest work had already settled, and its row \
             stays as it settled. Only the Watches it left running, which could have woken it, \
             were stopped."
        }
        BrokeredStop::WithdrewPrompt => {
            "The Subagent had not begun: the work waiting to begin it was withdrawn before it \
             started, so there was nothing running to stop."
        }
        BrokeredStop::NothingRunning => {
            "The Subagent was not working: its latest work had already settled, so there was \
             nothing to stop."
        }
    };
    json!({ "session_id": subagent, "stopped": false, "reason": reason })
}

/// What `send_to_subagent` is refused with for a message that says nothing.
const EMPTY_MESSAGE: &str =
    "send_to_subagent's `message` is empty; say what the Subagent is to do.";

/// What `send_to_subagent` answers.
#[derive(Debug, Serialize)]
struct SendAnswer {
    session_id: SessionId,
    delivered: Delivered,
}

/// How a message `send_to_subagent` sent was delivered, spelled as its
/// description spells it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivered {
    /// It began a new stretch of the Subagent's work.
    Resumed,
    /// It reached the work the Subagent was doing.
    Steered,
    /// It waits behind the work the Subagent is doing, to begin a new stretch
    /// of its own once that work settles.
    Queued,
}

impl From<DeliveryOutcome> for Delivered {
    fn from(delivery: DeliveryOutcome) -> Self {
        match delivery {
            DeliveryOutcome::Resumed => Self::Resumed,
            DeliveryOutcome::Steered => Self::Steered,
            DeliveryOutcome::Queued => Self::Queued,
        }
    }
}

/// What `stop_subagent` takes: the one Subagent to stop.
const STOP_TAKES: [&str; 1] = ["id"];

/// What `send_to_subagent` was called with: the Subagent to send to, what it
/// is to do next, the caller's few words on that, where it gave any, and how
/// it is to reach a Subagent at work.
#[derive(Debug, Eq, PartialEq)]
struct SendArguments {
    inactivity_timeout_seconds: Option<u64>,
    id: SessionId,
    message: String,
    summary: Option<String>,
    delivery: DeliveryMode,
}

fn inactivity_property() -> Value {
    json!({"type": "integer", "minimum": 60, "description": "Seconds of silence before each inactivity notice for this work."})
}

fn inactivity_interval(arguments: &Map<String, Value>) -> Result<Option<u64>, ToolRefusal> {
    arguments
        .get("inactivity_timeout_seconds")
        .map(|value| {
            value.as_u64().filter(|n| *n >= 60).ok_or_else(|| {
                ToolRefusal::new(
                    "inactivity_timeout_seconds must be a whole number of at least 60 seconds.",
                )
            })
        })
        .transpose()
}

impl SendArguments {
    /// Everything a call may name.
    const TAKES: [&'static str; 5] = [
        "id",
        "message",
        "summary",
        "delivery",
        "inactivity_timeout_seconds",
    ];
    /// How `delivery` may be spelled, each as it is delivered.
    const DELIVERIES: [(&'static str, DeliveryMode); 2] = [
        ("steer", DeliveryMode::Steer),
        ("queue", DeliveryMode::Queue),
    ];
    /// An interval adjustment needs no message.
    const REQUIRED: [&'static str; 1] = ["id"];

    fn read(arguments: &Map<String, Value>) -> Result<Self, ToolRefusal> {
        let id = named_subagent(BrokerTool::SendToSubagent, arguments, &Self::TAKES)?;
        let message = match arguments.get("message") {
            Some(Value::String(message)) => message.clone(),
            None | Some(Value::Null) => {
                return Err(ToolRefusal::new(
                    "send_to_subagent needs `message`, what the Subagent is to do next.",
                ));
            }
            Some(_) => {
                return Err(ToolRefusal::new(
                    "send_to_subagent's `message` must be a string.",
                ));
            }
        };
        if message.trim().is_empty() {
            return Err(ToolRefusal::new(EMPTY_MESSAGE));
        }
        // A summary that says nothing is none, and the row reads the message's
        // first line as it does when none was given.
        let summary = match arguments.get("summary") {
            None | Some(Value::Null) => None,
            Some(Value::String(summary)) => {
                let summary = summary.trim();
                (!summary.is_empty()).then(|| summary.to_owned())
            }
            Some(_) => {
                return Err(ToolRefusal::new(
                    "send_to_subagent's `summary` must be a string.",
                ));
            }
        };
        // Left out, a message steers a Subagent at work, as it always has.
        let delivery = match arguments.get("delivery") {
            None | Some(Value::Null) => DeliveryMode::default(),
            Some(Value::String(delivery)) => Self::DELIVERIES
                .iter()
                .find(|(spelled, _)| spelled == delivery)
                .map(|(_, delivery)| *delivery)
                .ok_or_else(|| {
                    ToolRefusal(format!(
                        "send_to_subagent's `delivery` is \"steer\" or \"queue\", not \
                         {delivery:?}."
                    ))
                })?,
            Some(_) => {
                return Err(ToolRefusal::new(
                    "send_to_subagent's `delivery` is \"steer\" or \"queue\".",
                ));
            }
        };
        Ok(Self {
            id,
            message,
            summary,
            delivery,
            inactivity_timeout_seconds: inactivity_interval(arguments)?,
        })
    }
}

/// What `wait_subagents` was called with: the Subagents to wait on, where it
/// named any, and the timeout it keeps.
#[derive(Debug, Eq, PartialEq)]
struct WaitArguments {
    /// `None` when the call named none, to wait on every Subagent the caller
    /// spawned that is working.
    ids: Option<Vec<SessionId>>,
    timeout_seconds: u64,
}

impl WaitArguments {
    const TAKES: [&'static str; 2] = ["ids", "timeout_seconds"];

    fn read(arguments: &Map<String, Value>) -> Result<Self, ToolRefusal> {
        takes_only(BrokerTool::WaitSubagents, arguments, &Self::TAKES)?;
        let ids = match arguments.get("ids") {
            None | Some(Value::Null) => None,
            Some(Value::Array(ids)) if ids.is_empty() => None,
            Some(Value::Array(ids)) => {
                let mut named = Vec::with_capacity(ids.len());
                for id in ids {
                    let id = serde_json::from_value::<SessionId>(id.clone()).map_err(|_| {
                        ToolRefusal::new(format!(
                            "wait_subagents' `ids` must be the session_ids spawn_subagent \
                             answered with; {id} is not a session_id."
                        ))
                    })?;
                    if !named.contains(&id) {
                        named.push(id);
                    }
                }
                Some(named)
            }
            Some(_) => {
                return Err(ToolRefusal::new(
                    "wait_subagents' `ids` must be a list of the session_ids spawn_subagent \
                     answered with.",
                ));
            }
        };
        let timeout_seconds = match arguments.get("timeout_seconds") {
            None | Some(Value::Null) => wait::DEFAULT_TIMEOUT_SECONDS,
            Some(Value::Number(seconds)) => {
                wait::kept_timeout(seconds.as_f64().unwrap_or(f64::MAX))
            }
            Some(_) => {
                return Err(ToolRefusal::new(format!(
                    "wait_subagents' `timeout_seconds` must be a number of seconds, from {} to {}.",
                    wait::MIN_TIMEOUT_SECONDS,
                    wait::MAX_TIMEOUT_SECONDS
                )));
            }
        };
        Ok(Self {
            ids,
            timeout_seconds,
        })
    }
}

/// What `spawn_subagent` was called with, each argument checked for the shape
/// its schema gives it.
#[derive(Debug, Eq, PartialEq)]
struct SpawnArguments {
    inactivity_timeout_seconds: Option<u64>,
    provider: String,
    model: String,
    options: Map<String, Value>,
    name: String,
    description: String,
    prompt: String,
    /// The Worktree the Subagent is to begin in, by a name already shaped as
    /// every Managed Worktree's is, of the Repository `directory` lies in, or
    /// the caller's where it names none; `None` to begin in the directory.
    worktree: Option<String>,
    /// The directory the Subagent is to work in, as the call wrote it — an
    /// absolute path, or one beginning with `~` — for the Server it works on
    /// to read in its own syntax; `None` to work where the caller does.
    directory: Option<String>,
    /// The Remote the Subagent is to work on, by its name; `None` for this
    /// server.
    origin: Option<String>,
}

impl SpawnArguments {
    /// What every caller may name.
    const TAKES: [&'static str; 8] = [
        "inactivity_timeout_seconds",
        "provider",
        "model",
        "options",
        "name",
        "description",
        "prompt",
        "worktree",
    ];
    /// What a call must name.
    const REQUIRED: [&'static str; 5] = ["provider", "model", "name", "description", "prompt"];

    /// What a caller offered what `profile` offers may name: besides
    /// [`Self::TAKES`], a `directory` where it reaches other directories, and
    /// an `origin` where it reaches Remotes.
    fn takes(profile: BrokerProfile) -> Vec<&'static str> {
        let mut takes = Self::TAKES.to_vec();
        if profile.reaches_directories() {
            takes.push("directory");
        }
        if BrokerTool::SpawnSubagent.takes_origin_from(profile) {
            takes.push("origin");
        }
        takes
    }

    fn read(profile: BrokerProfile, arguments: &Map<String, Value>) -> Result<Self, ToolRefusal> {
        if !profile.reaches_directories() && arguments.contains_key("directory") {
            return Err(ToolRefusal::new(
                "spawn_subagent takes no `directory` from you: the subagents you spawn work in \
                 your own workspace, as the user's broker.crossWorkspaceSubagents setting keeps \
                 them; call it again without `directory`, or name a `worktree` of your \
                 repository. Nothing was spawned.",
            ));
        }
        if !BrokerTool::SpawnSubagent.takes_origin_from(profile) && arguments.contains_key("origin")
        {
            return Err(ToolRefusal::new(match profile.role() {
                BrokerRole::PeersSubagent => {
                    "spawn_subagent takes no `origin` from you: you were spawned from another \
                     machine, and the subagents you spawn work on this one alone; call it again \
                     without `origin`. Nothing was spawned."
                }
                BrokerRole::Agent | BrokerRole::Sidekick => {
                    "spawn_subagent takes no `origin` from you: the subagents you spawn work on \
                     this machine, as the user's broker.crossWorkspaceSubagents setting keeps \
                     them; call it again without `origin`. Nothing was spawned."
                }
            }));
        }
        takes_only(BrokerTool::SpawnSubagent, arguments, &Self::takes(profile))?;
        let text = |argument: &str| match arguments.get(argument) {
            Some(Value::String(text)) => Ok(text.clone()),
            None | Some(Value::Null) => Err(ToolRefusal::new(format!(
                "spawn_subagent needs `{argument}`."
            ))),
            Some(_) => Err(ToolRefusal::new(format!(
                "spawn_subagent's `{argument}` must be a string."
            ))),
        };
        let options = match arguments.get("options") {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(options)) => options.clone(),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "spawn_subagent's `options` must be an object from model option id to value.",
                ));
            }
        };
        let worktree = match arguments.get("worktree") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(worktree_name(name)?),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "spawn_subagent's `worktree` must be a string, the name of a worktree.",
                ));
            }
        };
        let directory = match arguments.get("directory") {
            None | Some(Value::Null) => None,
            Some(Value::String(directory)) => Some(spawn_directory(directory)?),
            Some(_) => {
                return Err(ToolRefusal::new(
                    "spawn_subagent's `directory` must be a string: an absolute path, or one \
                     beginning with ~.",
                ));
            }
        };
        let origin = match origins::origin(BrokerTool::SpawnSubagent, arguments)? {
            Outlook::Local => None,
            Outlook::Remote(name) => Some(name),
        };
        if origin.is_some() && directory.is_none() {
            return Err(ToolRefusal::new(
                "spawn_subagent needs `directory` beside `origin`: the absolute path of the \
                 directory on that remote for the subagent to work in, as that machine writes \
                 paths, or one beginning with ~ for its user's home; list_workspaces with the \
                 same `origin` names its workspaces. Nothing was spawned.",
            ));
        }
        let read = Self {
            inactivity_timeout_seconds: inactivity_interval(arguments)?,
            provider: text("provider")?,
            model: text("model")?,
            options,
            name: text("name")?,
            description: text("description")?,
            prompt: text("prompt")?,
            worktree,
            directory,
            origin,
        };
        if read.name.trim().is_empty() {
            return Err(ToolRefusal::new(
                "spawn_subagent's `name` is empty; give the subagent a short name.",
            ));
        }
        if read.prompt.trim().is_empty() {
            return Err(ToolRefusal::new(
                "spawn_subagent's `prompt` is empty; say what the subagent is to do.",
            ));
        }
        Ok(read)
    }
}

/// `written` as a spawn's `directory`: an absolute path, or one beginning
/// with `~` for the home of the user the Server it names runs as, kept as
/// written, since a Remote reads it in its own syntax. A relative path is
/// refused, since nothing a Subagent elsewhere could read it against is the
/// caller's to say.
fn spawn_directory(written: &str) -> Result<String, ToolRefusal> {
    if written.trim().is_empty() {
        return Err(ToolRefusal::new(
            "spawn_subagent's `directory` is empty; name a directory, or leave it out for the \
             subagent to work where you do.",
        ));
    }
    if written.starts_with('~') || is_absolute_anywhere(written) {
        return Ok(written.to_owned());
    }
    Err(ToolRefusal::new(format!(
        "spawn_subagent's `directory` must be an absolute path, or one beginning with ~ for the \
         home of the machine it names, and `{written}` is relative; give the whole path, as \
         list_workspaces gives a workspace's. Nothing was spawned."
    )))
}

/// Whether `written` is an absolute path on some machine Shaman runs on —
/// rooted as Unix roots one, or at a Windows drive or share — since a path
/// for a Remote is read in that Remote's syntax, not this machine's. This
/// machine judges again, by its own syntax, a path it is to read itself.
fn is_absolute_anywhere(written: &str) -> bool {
    let bytes = written.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    written.starts_with('/') || written.starts_with("\\\\") || drive
}

/// `name` as a spawn's `worktree`, which must already be the name Shaman would
/// shape it into, since a name shaped silently could address a Worktree the
/// Agent never meant: refused otherwise, naming the shape to retry with.
fn worktree_name(name: &str) -> Result<String, ToolRefusal> {
    if name.trim().is_empty() {
        return Err(ToolRefusal::new(
            "spawn_subagent's `worktree` is empty; name the worktree, or leave it out for the \
             subagent to work where you do.",
        ));
    }
    match crate::source_control::naming::shape_it_would_take(name) {
        None => Ok(name.to_owned()),
        Some(shaped) => Err(ToolRefusal::new(format!(
            "spawn_subagent's `worktree` must be a name as Shaman shapes one, lowercase words \
             joined by hyphens, at most five words and 32 characters, and `{name}` is not; retry \
             with `{shaped}`. Nothing was spawned."
        ))),
    }
}

/// The Agent Selection a spawn asked for, checked against the Model Catalog
/// as `list_providers` reads it: the Provider hosted, turned on, and usable
/// now; the Model one it offers and will run; and each Model Option named one
/// the Model has, set to a value it takes. Options left out take the Model's
/// defaults. A refusal names what was wrong and what may be chosen instead.
fn requested_selection(
    catalog: &ModelCatalog,
    provider: &str,
    model: &str,
    options: &Map<String, Value>,
) -> Result<AgentSelection, ToolRefusal> {
    let Some(hosted) = catalog
        .providers
        .iter()
        .find(|hosted| hosted.provider.as_str() == provider)
    else {
        let hosted = listed(
            catalog
                .providers
                .iter()
                .map(|hosted| hosted.provider.as_str()),
        );
        return Err(ToolRefusal::new(format!(
            "Shaman hosts no Provider `{provider}`; the Providers it hosts are {hosted}. Call \
             list_providers to see which may be chosen."
        )));
    };
    let mut models = match choosable(hosted) {
        Choosable::Disabled => {
            return Err(ToolRefusal::new(format!(
                "Provider `{provider}` is turned off in Shaman; ask the user to turn it back \
                 on, or choose another Provider."
            )));
        }
        Choosable::Unavailable { detail, fix, .. } => {
            return Err(ToolRefusal::new(format!(
                "Provider `{provider}` {} Choose another Provider.",
                cannot_be_used_now(&detail, fix.as_deref())
            )));
        }
        Choosable::Models(models) => models,
    };
    let Some(descriptor) = models.find(|descriptor| descriptor.id.as_str() == model) else {
        return Err(ToolRefusal::new(format!(
            "Provider `{provider}` offers no Model `{model}`; choose one of {}.",
            listed(choosable_models(hosted).map(|descriptor| descriptor.id.as_str()))
        )));
    };
    let mut selection = descriptor.default_agent_selection();
    let offered = || descriptor.options_for_an_agent();
    for (option_id, value) in options {
        // A Routing Tier is told alike whether the user has one on offer or not, which is no
        // Agent's business; any other option only the user chooses, such as an ACP Provider's
        // `mode`, by the role the catalog lists it under, whatever ID its Provider gives it.
        if descriptor.leaves_to_the_user(option_id) {
            return Err(ToolRefusal::new(format!(
                "Model Option `{option_id}` is the user's alone to choose; leave it out, and \
                 Model `{model}` runs without one."
            )));
        }
        let Some(option) = offered().find(|option| option.id.as_str() == option_id) else {
            return Err(ToolRefusal::new(if offered().next().is_none() {
                format!("Model `{model}` has no Model Options; leave out `{option_id}`.")
            } else {
                format!(
                    "Model `{model}` has no Model Option `{option_id}`; its Model Options are {}.",
                    listed(offered().map(|option| option.id.as_str()))
                )
            }));
        };
        let chosen = option_value(option, value)?;
        if let Some(selected) = selection
            .options
            .iter_mut()
            .find(|selected| selected.id == option.id)
        {
            selected.value = chosen;
        }
    }
    Ok(selection)
}

/// The value `value` sets Model Option `option` to, if it is one the option
/// takes.
fn option_value(
    option: &ModelOptionDescriptor,
    value: &Value,
) -> Result<ModelOptionValue, ToolRefusal> {
    let id = &option.id;
    match (&option.kind, value) {
        (ModelOptionKind::Select { choices, .. }, value) => {
            let offered = || {
                listed(
                    choices
                        .iter()
                        .filter(|choice| choice.availability == ModelAvailability::Available)
                        .map(|choice| choice.id.as_str()),
                )
            };
            let Value::String(choice) = value else {
                return Err(ToolRefusal::new(format!(
                    "Model Option `{id}` takes a choice id as a string: one of {}.",
                    offered()
                )));
            };
            if !choices.iter().any(|offered| {
                offered.id.as_str() == choice
                    && offered.availability == ModelAvailability::Available
            }) {
                return Err(ToolRefusal::new(format!(
                    "Model Option `{id}` has no choice `{choice}`; choose one of {}.",
                    offered()
                )));
            }
            Ok(ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new(choice.clone()),
            })
        }
        (ModelOptionKind::Toggle { .. }, Value::Bool(enabled)) => {
            Ok(ModelOptionValue::Toggle { enabled: *enabled })
        }
        (ModelOptionKind::Toggle { .. }, _) => Err(ToolRefusal::new(format!(
            "Model Option `{id}` is a toggle and takes true or false."
        ))),
        (ModelOptionKind::Unknown, _) => Err(ToolRefusal::new(format!(
            "Model Option `{id}` is of a kind this Shaman does not know, so nothing given here sets it."
        ))),
    }
}

/// Ids as a refusal lists them: each quoted, in the order given.
fn listed<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    let listed = ids.map(|id| format!("`{id}`")).collect::<Vec<_>>();
    if listed.is_empty() {
        "none".to_owned()
    } else {
        listed.join(", ")
    }
}

fn takes_no_arguments(tool: BrokerTool, arguments: &Map<String, Value>) -> Result<(), ToolRefusal> {
    if arguments.is_empty() {
        return Ok(());
    }
    let named = arguments.keys().cloned().collect::<Vec<_>>().join(", ");
    Err(ToolRefusal(format!(
        "{} takes no arguments; call it again without {named}.",
        tool.name()
    )))
}

/// What `list_providers` answers.
#[derive(Debug, Serialize)]
struct ProviderListing {
    providers: Vec<ListedProvider>,
    /// The Remote whose Providers these are, and nothing for this server's.
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
}

#[derive(Debug, Serialize)]
struct ListedProvider {
    id: ProviderId,
    name: String,
    enabled: bool,
    /// `None` for a Provider the user turned off: Shaman never checked it, so
    /// there is no Availability to report.
    available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<UnavailableReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fix: Option<String>,
    models: Vec<ListedModel>,
}

/// Why a listed Provider cannot be used now: one of the conditions the
/// Tool's description names, spelled as it names them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum UnavailableReason {
    NotInstalled,
    NotSignedIn,
    IncompatibleVersion,
    /// Shaman could not learn the Provider's Models, for no reason it can name.
    CatalogFailed,
    /// Shaman is still asking the Provider for its Models for the first time.
    Checking,
}

impl From<ProviderUnavailability> for UnavailableReason {
    fn from(reason: ProviderUnavailability) -> Self {
        match reason {
            ProviderUnavailability::NotInstalled => Self::NotInstalled,
            ProviderUnavailability::NotSignedIn => Self::NotSignedIn,
            ProviderUnavailability::IncompatibleVersion => Self::IncompatibleVersion,
            ProviderUnavailability::Unknown => Self::CatalogFailed,
        }
    }
}

#[derive(Debug, Serialize)]
struct ListedModel {
    id: ModelId,
    name: String,
    description: String,
    default: bool,
    options: Vec<ListedOption>,
}

#[derive(Debug, Serialize)]
struct ListedOption {
    id: ModelOptionId,
    name: String,
    #[serde(flatten)]
    kind: ListedOptionKind,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ListedOptionKind {
    Select {
        choices: Vec<ListedChoice>,
        default: ModelOptionChoiceId,
    },
    Toggle {
        default: bool,
    },
    /// A kind of option only a newer Server knows, which no value given here
    /// can set.
    Unknown,
}

#[derive(Debug, Serialize)]
struct ListedChoice {
    id: ModelOptionChoiceId,
    name: String,
}

/// The Model Catalog as an Agent choosing where to delegate reads it: every
/// hosted Provider, whether the user has it on, whether it can be used now and
/// why not, and — only where it can — the Models and Model Option choices that
/// may be selected. A Model or choice the Provider lists but will not run is
/// left out, since naming it could only be refused.
fn provider_listing(catalog: ModelCatalog) -> ProviderListing {
    ProviderListing {
        providers: catalog.providers.into_iter().map(listed_provider).collect(),
        origin: None,
    }
}

/// Whether an Agent may choose from a Provider's catalog now: the one reading
/// `list_providers` reports and `spawn_subagent` checks a spawn against, so
/// neither offers what the other refuses.
enum Choosable<'a> {
    /// The user has turned the Provider off, so Shaman never checked it.
    Disabled,
    /// It cannot be used now, for the reason given, which says what to tell
    /// the user, and — where the Provider named one — what the user does to
    /// fix it.
    Unavailable {
        reason: UnavailableReason,
        detail: String,
        fix: Option<String>,
    },
    /// It can be used now, and these are the Models it will run.
    Models(Box<dyn Iterator<Item = &'a ModelDescriptor> + 'a>),
}

fn choosable(catalog: &ProviderModelCatalog) -> Choosable<'_> {
    match &catalog.status {
        ProviderCatalogStatus::Disabled => Choosable::Disabled,
        ProviderCatalogStatus::Unavailable {
            reason,
            message,
            fix,
        } => Choosable::Unavailable {
            reason: UnavailableReason::from(*reason),
            detail: message.clone(),
            fix: Some(fix.clone()),
        },
        ProviderCatalogStatus::Failed { message } => Choosable::Unavailable {
            reason: UnavailableReason::CatalogFailed,
            detail: message.clone(),
            fix: None,
        },
        // A first discovery still in flight has nothing to offer yet; a
        // re-check of Models already known leaves them selectable.
        ProviderCatalogStatus::Refreshing if catalog.models.is_empty() => Choosable::Unavailable {
            reason: UnavailableReason::Checking,
            detail: "Shaman is still asking this Provider for its Models; ask again shortly."
                .to_owned(),
            fix: None,
        },
        ProviderCatalogStatus::Fresh
        | ProviderCatalogStatus::Warning { .. }
        | ProviderCatalogStatus::Stale { .. }
        | ProviderCatalogStatus::Refreshing => {
            Choosable::Models(Box::new(choosable_models(catalog)))
        }
        ProviderCatalogStatus::Unknown => Choosable::Unavailable {
            reason: UnavailableReason::CatalogFailed,
            detail: "This Provider's Models stand in a way this Shaman does not know.".to_owned(),
            fix: None,
        },
    }
}

/// The Models a usable Provider will run: a Model it lists but will not run
/// is left out, since naming it could only be refused.
fn choosable_models(catalog: &ProviderModelCatalog) -> impl Iterator<Item = &ModelDescriptor> {
    catalog
        .models
        .iter()
        .filter(|model| model.availability == ModelAvailability::Available)
}

fn listed_provider(catalog: ProviderModelCatalog) -> ListedProvider {
    let listed = |available, reason, detail, fix, models| ListedProvider {
        id: catalog.provider.clone(),
        name: catalog.display_name.clone(),
        enabled: !matches!(catalog.status, ProviderCatalogStatus::Disabled),
        available,
        reason,
        detail,
        fix,
        models,
    };
    match choosable(&catalog) {
        Choosable::Disabled => listed(None, None, None, None, Vec::new()),
        Choosable::Unavailable {
            reason,
            detail,
            fix,
        } => listed(Some(false), Some(reason), Some(detail), fix, Vec::new()),
        Choosable::Models(models) => listed(
            Some(true),
            None,
            None,
            None,
            models.map(listed_model).collect(),
        ),
    }
}

/// What a refusal says of a Provider that cannot be used now: why, as
/// `detail` puts it, and what the user does to fix it where the Provider named
/// that, so the Agent refused can pass both on.
fn cannot_be_used_now(detail: &str, fix: Option<&str>) -> String {
    match fix {
        Some(fix) => format!(
            "cannot be used now: {}; to fix it, the user can {fix}.",
            detail.trim_end_matches('.')
        ),
        None => format!("cannot be used now: {detail}"),
    }
}

fn listed_model(model: &ModelDescriptor) -> ListedModel {
    ListedModel {
        id: model.id.clone(),
        name: model.display_name.clone(),
        description: model.description.clone(),
        default: model.is_default,
        options: model.options_for_an_agent().map(listed_option).collect(),
    }
}

fn listed_option(option: &ModelOptionDescriptor) -> ListedOption {
    ListedOption {
        id: option.id.clone(),
        name: option.label.clone(),
        kind: match &option.kind {
            ModelOptionKind::Select { choices, default } => ListedOptionKind::Select {
                choices: choices
                    .iter()
                    .filter(|choice| choice.availability == ModelAvailability::Available)
                    .map(|choice| ListedChoice {
                        id: choice.id.clone(),
                        name: choice.label.clone(),
                    })
                    .collect(),
                default: default.clone(),
            },
            ModelOptionKind::Toggle { default } => ListedOptionKind::Toggle { default: *default },
            ModelOptionKind::Unknown => ListedOptionKind::Unknown,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ModelOptionChoice, ModelOptionRole};

    fn catalog(status: ProviderCatalogStatus, models: Vec<ModelDescriptor>) -> ModelCatalog {
        ModelCatalog {
            providers: vec![ProviderModelCatalog {
                provider: ProviderId::new("codex"),
                display_name: "Codex".to_owned(),
                models,
                status,
                approval_posture: None,
                kind: None,
                capabilities: None,
            }],
        }
    }

    fn listed(status: ProviderCatalogStatus, models: Vec<ModelDescriptor>) -> Value {
        serde_json::to_value(provider_listing(catalog(status, models)))
            .expect("a Provider listing serializes")["providers"][0]
            .clone()
    }

    fn model(id: &str, availability: ModelAvailability) -> ModelDescriptor {
        let choice = |id: &str, availability| ModelOptionChoice {
            id: ModelOptionChoiceId::new(id),
            label: id.to_uppercase(),
            description: Some("not listed".to_owned()),
            availability,
        };
        ModelDescriptor {
            provider: ProviderId::new("codex"),
            id: ModelId::new(id),
            display_name: id.to_uppercase(),
            description: String::new(),
            is_default: false,
            availability,
            options: vec![ModelOptionDescriptor {
                id: ModelOptionId::new("effort"),
                label: "Effort".to_owned(),
                description: Some("not listed".to_owned()),
                role: ModelOptionRole::ReasoningEffort,
                kind: ModelOptionKind::Select {
                    choices: vec![
                        choice("low", ModelAvailability::Available),
                        choice("max", ModelAvailability::Unavailable),
                    ],
                    default: ModelOptionChoiceId::new("low"),
                },
            }],
            details: Default::default(),
        }
    }

    /// `runs`, whose Provider offers the user a Routing Tier on it.
    fn with_routing_tier() -> ModelCatalog {
        let mut runs = model("runs", ModelAvailability::Available);
        runs.options.push(ModelOptionDescriptor {
            id: ModelOptionId::new(crate::protocol::ROUTING_TIER_OPTION_ID),
            label: "Routing tier".to_owned(),
            description: None,
            role: ModelOptionRole::RoutingTier,
            kind: ModelOptionKind::Select {
                choices: vec![
                    ModelOptionChoice {
                        id: ModelOptionChoiceId::new("standard"),
                        label: "Standard".to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    },
                    ModelOptionChoice {
                        id: ModelOptionChoiceId::new("high"),
                        label: "High".to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    },
                ],
                default: ModelOptionChoiceId::new("standard"),
            },
        });
        catalog(ProviderCatalogStatus::Fresh, vec![runs])
    }

    /// Only the user chooses a Routing Tier, so an Agent's fan-out cannot spend at the highest one
    /// without them. An Agent never hears of one, and whatever it spawns runs without.
    #[test]
    fn an_agent_is_offered_no_routing_tier_and_its_subagents_run_without_one() {
        let listing = serde_json::to_value(provider_listing(with_routing_tier()))
            .expect("a Provider listing serializes");
        assert_eq!(
            listing["providers"][0]["models"][0]["options"]
                .as_array()
                .expect("a Model lists its options")
                .iter()
                .map(|option| option["id"].clone())
                .collect::<Vec<_>>(),
            [json!("effort")]
        );
        assert!(
            !listing.to_string().contains("routing_tier"),
            "nothing listed names it: {listing}"
        );

        let spawned =
            requested_selection(&with_routing_tier(), "codex", "runs", &options(json!({})))
                .expect("a spawn naming no option is fine");
        assert_eq!(spawned.routing_tier(), None);
        assert_eq!(
            spawned
                .options
                .iter()
                .map(|option| option.id.as_str())
                .collect::<Vec<_>>(),
            ["effort"],
            "the Model's other defaults stand"
        );
    }

    #[test]
    fn an_agent_naming_a_routing_tier_is_told_it_is_the_users_alone() {
        let named = options(json!({ "routing_tier": "high" }));
        let offered = requested_selection(&with_routing_tier(), "codex", "runs", &named)
            .expect_err("a tier on offer to the user is refused to an Agent");
        assert_eq!(
            offered.to_string(),
            "Model Option `routing_tier` is the user's alone to choose; leave it out, and Model \
             `runs` runs without one."
        );
        let not_offered = requested_selection(
            &catalog(
                ProviderCatalogStatus::Fresh,
                vec![model("runs", ModelAvailability::Available)],
            ),
            "codex",
            "runs",
            &named,
        )
        .expect_err("a tier on offer to no one is refused too");
        assert_eq!(
            not_offered.to_string(),
            offered.to_string(),
            "and an Agent learns nothing of whether the user has them turned on"
        );
    }

    /// `runs`, whose ACP Provider offers the user a `mode` on it, under an ID of its own.
    fn with_mode() -> ModelCatalog {
        let mut runs = model("runs", ModelAvailability::Available);
        runs.options.push(ModelOptionDescriptor {
            id: ModelOptionId::new("approval_mode"),
            label: "Mode".to_owned(),
            description: None,
            role: ModelOptionRole::Mode,
            kind: ModelOptionKind::Select {
                choices: ["default", "yolo"]
                    .map(|id| ModelOptionChoice {
                        id: ModelOptionChoiceId::new(id),
                        label: id.to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    })
                    .to_vec(),
                default: ModelOptionChoiceId::new("default"),
            },
        });
        catalog(ProviderCatalogStatus::Fresh, vec![runs])
    }

    /// Some ACP Providers' `mode` relaxes what they ask permission for, so only the user chooses
    /// one: an Agent never hears of it, is refused naming it by whatever ID it goes by, and
    /// whatever it spawns runs under the Provider's own default (ADR-0093).
    #[test]
    fn an_agent_is_offered_no_mode_and_is_told_it_is_the_users_alone() {
        let listing = serde_json::to_value(provider_listing(with_mode()))
            .expect("a Provider listing serializes");
        assert!(
            !listing.to_string().contains("approval_mode"),
            "nothing listed names it: {listing}"
        );

        let spawned = requested_selection(&with_mode(), "codex", "runs", &options(json!({})))
            .expect("a spawn naming no option is fine");
        assert_eq!(
            spawned
                .options
                .iter()
                .map(|option| option.id.as_str())
                .collect::<Vec<_>>(),
            ["effort"]
        );

        let refused = requested_selection(
            &with_mode(),
            "codex",
            "runs",
            &options(json!({ "approval_mode": "yolo" })),
        )
        .expect_err("a mode is refused to an Agent");
        assert_eq!(
            refused.to_string(),
            "Model Option `approval_mode` is the user's alone to choose; leave it out, and Model \
             `runs` runs without one."
        );
    }

    /// A Sidekick never adds, logs in to or removes a Relay, nor changes
    /// whether its Server Serves through one, so nothing it does can open its
    /// machine to another, nor asks one which machines are logged in there;
    /// and no other Agent is offered more than it is.
    #[test]
    fn no_tool_any_agent_is_offered_reaches_a_relay() {
        for tool in BrokerTool::ALL {
            for profile in PROFILES {
                assert!(
                    !tool.name().contains("relay")
                        && !tool.name().contains("machine")
                        && !tool.description(profile).to_lowercase().contains("relay"),
                    "{} reaches a Relay",
                    tool.name()
                );
            }
        }
    }

    #[test]
    fn only_the_models_and_choices_a_provider_will_run_are_offered() {
        let listed = listed(
            ProviderCatalogStatus::Fresh,
            vec![
                model("runs", ModelAvailability::Available),
                model("refused", ModelAvailability::Unavailable),
            ],
        );
        assert_eq!(
            listed["models"],
            json!([{
                "id": "runs",
                "name": "RUNS",
                "description": "",
                "default": false,
                "options": [{
                    "id": "effort",
                    "name": "Effort",
                    "type": "select",
                    "choices": [{ "id": "low", "name": "LOW" }],
                    "default": "low",
                }],
            }])
        );
    }

    #[test]
    fn a_provider_with_known_models_is_available_whatever_its_catalog_is_doing() {
        for status in [
            ProviderCatalogStatus::Fresh,
            ProviderCatalogStatus::Warning {
                message: "update soon".to_owned(),
            },
            ProviderCatalogStatus::Stale {
                message: "the last check failed".to_owned(),
            },
            ProviderCatalogStatus::Refreshing,
        ] {
            let listed = listed(
                status.clone(),
                vec![model("runs", ModelAvailability::Available)],
            );
            assert_eq!(listed["available"], json!(true), "{status:?}");
            assert_eq!(listed["enabled"], json!(true), "{status:?}");
            assert_eq!(listed["models"].as_array().map(Vec::len), Some(1));
            assert!(listed.get("reason").is_none(), "{status:?}");
        }
    }

    #[test]
    fn a_provider_that_cannot_be_used_says_why_and_offers_nothing() {
        let known = vec![model("runs", ModelAvailability::Available)];
        for (status, models, reason, detail, fix) in [
            (
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotInstalled,
                    message: "could not launch `codex`".to_owned(),
                    fix: "install the Codex CLI".to_owned(),
                },
                known.clone(),
                "not_installed",
                "could not launch `codex`",
                Some("install the Codex CLI"),
            ),
            (
                ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::IncompatibleVersion,
                    message: "the Codex CLI speaks another protocol".to_owned(),
                    fix: "update the Codex CLI".to_owned(),
                },
                Vec::new(),
                "incompatible_version",
                "the Codex CLI speaks another protocol",
                Some("update the Codex CLI"),
            ),
            (
                ProviderCatalogStatus::Failed {
                    message: "model/list timed out".to_owned(),
                },
                Vec::new(),
                "catalog_failed",
                "model/list timed out",
                None,
            ),
        ] {
            let listed = listed(status.clone(), models);
            assert_eq!(listed["available"], json!(false), "{status:?}");
            assert_eq!(listed["reason"], json!(reason), "{status:?}");
            assert_eq!(listed["detail"], json!(detail), "{status:?}");
            assert_eq!(
                listed.get("fix"),
                fix.map(|fix| json!(fix)).as_ref(),
                "{status:?}"
            );
            assert_eq!(listed["models"], json!([]), "{status:?}");
        }

        let checking = listed(ProviderCatalogStatus::Refreshing, Vec::new());
        assert_eq!(checking["available"], json!(false));
        assert_eq!(checking["reason"], json!("checking"));
        assert!(
            checking.get("fix").is_none(),
            "Shaman names no fix for a Provider it is still asking"
        );
    }

    #[test]
    fn the_description_names_every_reason_a_provider_may_be_unavailable_for() {
        for reason in [
            UnavailableReason::NotInstalled,
            UnavailableReason::NotSignedIn,
            UnavailableReason::IncompatibleVersion,
            UnavailableReason::CatalogFailed,
            UnavailableReason::Checking,
        ] {
            let spelled = serde_json::to_value(reason)
                .expect("a reason serializes")
                .to_string();
            assert!(
                LIST_PROVIDERS_DESCRIPTION.contains(&spelled),
                "list_providers' description names {spelled}"
            );
        }
    }

    #[test]
    fn a_disabled_provider_reports_no_availability_because_it_was_never_checked() {
        assert_eq!(
            listed(ProviderCatalogStatus::Disabled, Vec::new()),
            json!({
                "id": "codex",
                "name": "Codex",
                "enabled": false,
                "available": null,
                "models": [],
            })
        );
    }

    /// Every profile a caller may be offered.
    const PROFILES: [BrokerProfile; 6] = [
        BrokerProfile::SIDEKICK,
        BrokerProfile::new(BrokerRole::Sidekick, false),
        BrokerProfile::REACHING,
        BrokerProfile::CONFINED,
        BrokerProfile::PEERS,
        BrokerProfile::CONFINED_PEERS,
    ];

    /// The four profiles of ADR 0042 as amended: a Sidekick is offered every
    /// Tool and reaches every directory and Remote whatever the Setting
    /// holds; an ordinary Agent is offered every Agent's Tool, and
    /// `list_remotes` with a `directory` and an `origin` only while the
    /// Setting is on; a Subagent a Peer spawned here is never offered a
    /// Remote, and a `directory` only while the Setting here is on.
    #[test]
    fn each_profile_is_offered_its_tools_and_its_reach() {
        let names = |profile| {
            BrokerTool::offered_to(profile)
                .map(BrokerTool::name)
                .collect::<Vec<_>>()
        };
        let agents = [
            "list_providers",
            "spawn_subagent",
            "read_subagent",
            "send_to_subagent",
            "wait_subagents",
            "stop_subagent",
            "list_workspaces",
            "move_session",
            "read_visual_guide",
            "preview_visual",
            "publish_visual",
            "export_visual",
        ];
        assert_eq!(
            BrokerTool::offered_to(BrokerProfile::SIDEKICK).collect::<Vec<_>>(),
            BrokerTool::OWN
        );
        assert_eq!(
            BrokerTool::offered_to(BrokerProfile::new(BrokerRole::Sidekick, false))
                .collect::<Vec<_>>(),
            BrokerTool::OWN,
            "no Setting narrows a Sidekick"
        );
        assert_eq!(
            names(BrokerProfile::REACHING),
            [
                "list_providers",
                "spawn_subagent",
                "read_subagent",
                "send_to_subagent",
                "wait_subagents",
                "stop_subagent",
                "list_workspaces",
                "list_remotes",
                "move_session",
                "read_visual_guide",
                "preview_visual",
                "publish_visual",
                "export_visual",
            ]
        );
        for confined in [
            BrokerProfile::CONFINED,
            BrokerProfile::PEERS,
            BrokerProfile::CONFINED_PEERS,
        ] {
            assert_eq!(names(confined), agents, "{confined:?}");
        }
        assert!(
            BrokerTool::OWN
                .iter()
                .skip_while(|tool| !tool.is_sidekicks())
                .all(|tool| tool.is_sidekicks()),
            "every Agent's Tools are listed first, then a Sidekick's own"
        );
        let reach = |profile: BrokerProfile| {
            let schema = BrokerTool::SpawnSubagent.input_schema(profile);
            let takes = |argument| schema["properties"].get(argument).is_some();
            (takes("directory"), takes("origin"))
        };
        assert_eq!(reach(BrokerProfile::SIDEKICK), (true, true));
        assert_eq!(
            reach(BrokerProfile::new(BrokerRole::Sidekick, false)),
            (true, true)
        );
        assert_eq!(reach(BrokerProfile::REACHING), (true, true));
        assert_eq!(reach(BrokerProfile::CONFINED), (false, false));
        assert_eq!(reach(BrokerProfile::PEERS), (true, false));
        assert_eq!(reach(BrokerProfile::CONFINED_PEERS), (false, false));
        for tool in [BrokerTool::ListProviders, BrokerTool::ListWorkspaces] {
            for profile in PROFILES {
                assert_eq!(
                    tool.input_schema(profile)["properties"]
                        .get("origin")
                        .is_some(),
                    profile.reaches_remotes(),
                    "{} takes an `origin` from {profile:?} exactly where it reaches Remotes",
                    tool.name()
                );
            }
        }
        for profile in [
            BrokerProfile::REACHING,
            BrokerProfile::CONFINED,
            BrokerProfile::PEERS,
            BrokerProfile::CONFINED_PEERS,
        ] {
            for tool in [
                BrokerTool::ListSessions,
                BrokerTool::ReadSession,
                BrokerTool::AnswerQuestionnaire,
                BrokerTool::SetWorkspaceDescription,
                BrokerTool::CloneWorkspace,
                BrokerTool::ListSettings,
                BrokerTool::DescribeSetting,
                BrokerTool::SetSetting,
                BrokerTool::StoreMemory,
                BrokerTool::SearchMemory,
                BrokerTool::RecallMemory,
                BrokerTool::UpdateMemory,
                BrokerTool::ForgetMemory,
            ] {
                assert!(
                    !tool.is_offered_to(profile),
                    "{} is a Sidekick's alone",
                    tool.name()
                );
            }
            assert!(
                BrokerTool::MoveSession.input_schema(profile)["properties"]
                    .get("origin")
                    .is_none(),
                "an ordinary Agent's move_session stays bounded by where it works"
            );
        }
        assert!(!BrokerTool::CloneWorkspace.is_read_only());
    }

    /// A caller's Tools are told as its profile reads them: only a caller
    /// reaching Remotes reads of one in `list_providers`, `spawn_subagent`,
    /// `read_subagent` and `wait_subagents`, and only one reaching other
    /// directories reads of a `directory`.
    #[test]
    fn each_tool_is_described_to_a_caller_as_its_profile_reaches() {
        for profile in PROFILES {
            for tool in [
                BrokerTool::ListProviders,
                BrokerTool::SpawnSubagent,
                BrokerTool::ReadSubagent,
                BrokerTool::WaitSubagents,
            ] {
                let described = tool.description(profile);
                assert_eq!(
                    described.contains("\"origin\""),
                    profile.reaches_remotes(),
                    "{} as {profile:?} reads it: {described}",
                    tool.name()
                );
            }
            let spawn = BrokerTool::SpawnSubagent.description(profile);
            assert_eq!(
                spawn.contains("\"directory\", the directory"),
                profile.reaches_directories(),
                "{profile:?}: {spawn}"
            );
            assert!(
                spawn.contains("\"directory\": \"...\""),
                "every caller is answered where its Subagent works: {spawn}"
            );
        }
    }

    /// A Memory's title, body and tags are the Sidekick's own words, so its
    /// Transcript keeps a call storing or changing one as it was made.
    #[test]
    fn a_memory_tools_call_stands_in_the_transcript_as_the_sidekick_made_it() {
        let stored = json!({
            "title": "How the user reviews",
            "body": "Never squash without asking.",
            "tags": ["review"],
        });
        for tool in [BrokerTool::StoreMemory, BrokerTool::UpdateMemory] {
            assert_eq!(*tool.recorded_arguments(&stored), stored);
        }
        assert!(BrokerTool::SearchMemory.is_read_only() && BrokerTool::RecallMemory.is_read_only());
        assert!(
            !BrokerTool::StoreMemory.is_read_only()
                && !BrokerTool::UpdateMemory.is_read_only()
                && !BrokerTool::ForgetMemory.is_read_only()
        );
    }

    /// A Remote shares its Sessions, Workspaces and Providers and nothing
    /// else, so only a Tool reading or acting on those, or delegating work
    /// there, takes an `origin`: one says so to take it, a Sidekick's schema
    /// offers it exactly then, and the one place an `origin` is read refuses
    /// it to every other Tool — a Settings or Memory Tool among them,
    /// whatever it is given. A caller reaching no Remote is shown none.
    #[test]
    fn a_tool_takes_an_origin_only_where_it_opts_in_and_only_from_a_caller_reaching_remotes() {
        for tool in BrokerTool::ALL {
            assert_eq!(
                tool.input_schema(BrokerProfile::SIDEKICK)["properties"]
                    .get("origin")
                    .is_some(),
                tool.takes_origin(),
                "{} offers a Sidekick an `origin` exactly where it takes one",
                tool.name()
            );
            for profile in PROFILES {
                assert_eq!(
                    tool.is_offered_to(profile)
                        && tool.input_schema(profile)["properties"]
                            .get("origin")
                            .is_some(),
                    tool.is_offered_to(profile) && tool.takes_origin_from(profile),
                    "{} shows {profile:?} an `origin` exactly where it takes one from it",
                    tool.name()
                );
                assert!(
                    !tool.takes_origin_from(profile) || profile.reaches_remotes(),
                    "{} takes no `origin` from a caller reaching no Remote",
                    tool.name()
                );
            }
            let named = options(json!({ "origin": "workstation" }));
            if tool.takes_origin() {
                assert_eq!(
                    origins::origins(tool, &named),
                    Ok(crate::server::operations::Origins::One(
                        crate::protocol::Outlook::Remote("workstation".to_owned())
                    ))
                );
            } else {
                let refusal = origins::origin(tool, &named).expect_err("refused");
                assert!(
                    refusal.to_string().contains("takes no `origin`"),
                    "{refusal}"
                );
                assert!(origins::origins(tool, &named).is_err());
            }
        }
    }

    #[test]
    fn every_tool_is_found_by_the_name_it_is_listed_under() {
        for tool in BrokerTool::ALL {
            assert_eq!(BrokerTool::named(tool.name()), Some(tool));
            for profile in PROFILES {
                assert_eq!(tool.input_schema(profile)["type"], json!("object"));
                assert_eq!(
                    tool.input_schema(profile)["additionalProperties"],
                    json!(false),
                    "{} refuses an argument its schema does not name",
                    tool.name()
                );
            }
        }
        assert_eq!(BrokerTool::named("spawn_everything"), None);
    }

    /// Every Agent may learn where the user's other work lives, though only
    /// a Sidekick reaches a Remote's: an Agent's `list_workspaces` describes
    /// this server's Workspaces alone and takes no arguments, and a
    /// Sidekick's is as it always was.
    #[test]
    fn list_workspaces_is_described_to_each_caller_as_what_it_answers_that_caller() {
        let tool = BrokerTool::ListWorkspaces;
        let agents = tool.description(BrokerProfile::CONFINED);
        for unknown in [
            "Remote",
            "\"origin\"",
            "everywhere",
            "list_remotes",
            "list_sessions",
        ] {
            assert!(
                !agents.contains(unknown),
                "an Agent is told nothing of {unknown}: {agents}"
            );
        }
        assert!(
            !agents.contains(BrokerTool::SetWorkspaceDescription.name()),
            "nor of a Tool it is not offered: {agents}"
        );
        for field in [
            "\"workspace_id\"",
            "\"name\"",
            "\"path\"",
            "\"description\"",
            "\"icon\"",
            "\"repository\"",
        ] {
            assert!(
                agents.contains(field),
                "an Agent's rows carry {field} as a Sidekick's do: {agents}"
            );
        }
        assert!(
            agents.contains("Takes no arguments")
                && agents.contains("\"projects\"")
                && agents.contains("the Sidekick Workspace, is among them"),
            "{agents}"
        );
        assert_eq!(
            tool.input_schema(BrokerProfile::CONFINED),
            options(json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }))
        );
        assert_eq!(
            tool.description(BrokerProfile::SIDEKICK),
            workspaces::LIST_WORKSPACES_DESCRIPTION
        );
        assert!(
            tool.input_schema(BrokerProfile::SIDEKICK)["properties"]
                .get("origin")
                .is_some()
        );
    }

    #[test]
    fn stop_arguments_are_read_as_their_schema_gives_them() {
        let id = SessionId::new();
        let read =
            |arguments| named_subagent(BrokerTool::StopSubagent, &options(arguments), &STOP_TAKES);
        assert_eq!(read(json!({ "id": id })), Ok(id));
        for (value, says) in [
            (json!({}), "stop_subagent needs `id`"),
            (json!({ "id": null }), "stop_subagent needs `id`"),
            (json!({ "id": 7 }), "`id` must be the session_id"),
            (
                json!({ "id": "the researcher" }),
                "`id` must be the session_id",
            ),
            (
                json!({ "id": id, "force": true }),
                "stop_subagent takes no argument `force`; it takes `id`.",
            ),
        ] {
            let refusal = read(value)
                .expect_err("the arguments are refused")
                .to_string();
            assert!(refusal.contains(says), "{says:?} is said in {refusal:?}");
        }
    }

    #[test]
    fn stop_subagent_says_stopped_only_where_the_subagents_work_was_stopped() {
        let id = SessionId::new();
        assert_eq!(
            stop_answer(id, BrokeredStop::StoppedWork),
            json!({ "session_id": id, "stopped": true })
        );
        for (stop, says) in [
            (
                BrokeredStop::StoppedDelegatedWork,
                "The Subagents it delegated to, which were still working, were stopped",
            ),
            (
                BrokeredStop::StoppedWatches,
                "Only the Watches it left running",
            ),
            (BrokeredStop::WithdrewPrompt, "had not begun"),
            (BrokeredStop::NothingRunning, "nothing to stop"),
        ] {
            let answer = stop_answer(id, stop);
            assert_eq!(answer["session_id"], json!(id));
            assert_eq!(answer["stopped"], json!(false), "{stop:?}");
            assert!(
                answer["reason"]
                    .as_str()
                    .is_some_and(|reason| reason.contains(says)),
                "{stop:?} says {says:?}: {answer}"
            );
        }
    }

    #[test]
    fn stop_subagents_schema_requires_what_its_description_says_it_takes() {
        let schema = BrokerTool::StopSubagent.input_schema(BrokerProfile::CONFINED);
        for argument in STOP_TAKES {
            assert!(
                schema["properties"]
                    .as_object()
                    .is_some_and(|properties| properties.contains_key(argument)),
                "the schema takes {argument}"
            );
            assert!(
                STOP_SUBAGENT_DESCRIPTION.contains(&format!("\"{argument}\"")),
                "the description says what {argument} is"
            );
        }
        assert_eq!(schema["required"], json!(STOP_TAKES));
        assert_eq!(schema["additionalProperties"], json!(false));
        assert!(
            !BrokerTool::StopSubagent.is_read_only(),
            "a stop changes what Shaman holds"
        );
    }

    /// Codex's catalog with one Model that runs, carrying a select option
    /// with a choice it will not run and a toggle, and one Model it lists but
    /// will not run.
    fn spawnable(status: ProviderCatalogStatus) -> ModelCatalog {
        let mut runs = model("runs", ModelAvailability::Available);
        runs.options.push(ModelOptionDescriptor {
            id: ModelOptionId::new("fast"),
            label: "Fast".to_owned(),
            description: None,
            role: ModelOptionRole::Speed,
            kind: ModelOptionKind::Toggle { default: false },
        });
        catalog(
            status,
            vec![runs, model("refused", ModelAvailability::Unavailable)],
        )
    }

    fn options(options: Value) -> Map<String, Value> {
        let Value::Object(options) = options else {
            panic!("options are an object");
        };
        options
    }

    fn refused(catalog: &ModelCatalog, provider: &str, model: &str, chosen: Value) -> String {
        requested_selection(catalog, provider, model, &options(chosen))
            .expect_err("the spawn is refused")
            .to_string()
    }

    #[test]
    fn a_spawns_model_options_are_its_models_defaults_with_what_it_named_set() {
        let catalog = spawnable(ProviderCatalogStatus::Fresh);
        let selection = |chosen| {
            requested_selection(&catalog, "codex", "runs", &options(chosen))
                .expect("the spawn is taken")
        };
        let choice = |id: &str| ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new(id),
        };
        let values = |selection: AgentSelection| {
            selection
                .options
                .into_iter()
                .map(|option| (option.id.to_string(), option.value))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            values(selection(json!({}))),
            [
                ("effort".to_owned(), choice("low")),
                (
                    "fast".to_owned(),
                    ModelOptionValue::Toggle { enabled: false }
                ),
            ],
            "every option left out takes the Model's default"
        );
        assert_eq!(
            values(selection(json!({ "fast": true }))),
            [
                ("effort".to_owned(), choice("low")),
                (
                    "fast".to_owned(),
                    ModelOptionValue::Toggle { enabled: true }
                ),
            ],
            "an option named is set, the rest defaulted"
        );
        let chosen = selection(json!({}));
        assert_eq!(
            (chosen.provider, chosen.model),
            (ProviderId::new("codex"), ModelId::new("runs"))
        );
    }

    #[test]
    fn a_spawn_is_refused_anything_list_providers_would_not_offer_saying_what() {
        let fresh = spawnable(ProviderCatalogStatus::Fresh);
        for (catalog, provider, model, chosen, says) in [
            (
                &fresh,
                "claude",
                "runs",
                json!({}),
                "Shaman hosts no Provider `claude`; the Providers it hosts are `codex`",
            ),
            (
                &fresh,
                "codex",
                "refused",
                json!({}),
                "Provider `codex` offers no Model `refused`; choose one of `runs`",
            ),
            (
                &fresh,
                "codex",
                "runs",
                json!({ "effort": "max" }),
                "Model Option `effort` has no choice `max`; choose one of `low`",
            ),
            (
                &fresh,
                "codex",
                "runs",
                json!({ "effort": true }),
                "Model Option `effort` takes a choice id as a string: one of `low`",
            ),
            (
                &fresh,
                "codex",
                "runs",
                json!({ "fast": "on" }),
                "Model Option `fast` is a toggle and takes true or false",
            ),
            (
                &fresh,
                "codex",
                "runs",
                json!({ "speed": "fast" }),
                "Model `runs` has no Model Option `speed`; its Model Options are `effort`, `fast`",
            ),
            (
                &spawnable(ProviderCatalogStatus::Disabled),
                "codex",
                "runs",
                json!({}),
                "Provider `codex` is turned off in Shaman",
            ),
            (
                &spawnable(ProviderCatalogStatus::Unavailable {
                    reason: ProviderUnavailability::NotSignedIn,
                    message: "the Codex CLI holds no credentials.".to_owned(),
                    fix: "run `codex login`".to_owned(),
                }),
                "codex",
                "runs",
                json!({}),
                "Provider `codex` cannot be used now: the Codex CLI holds no credentials; to fix \
                 it, the user can run `codex login`. Choose another Provider.",
            ),
            (
                &catalog(ProviderCatalogStatus::Refreshing, Vec::new()),
                "codex",
                "runs",
                json!({}),
                "Shaman is still asking this Provider for its Models",
            ),
        ] {
            let refusal = refused(catalog, provider, model, chosen);
            assert!(refusal.contains(says), "{says:?} is said in {refusal:?}");
        }
    }

    #[test]
    fn a_model_already_known_may_be_spawned_on_while_its_catalog_is_checked_again() {
        requested_selection(
            &spawnable(ProviderCatalogStatus::Refreshing),
            "codex",
            "runs",
            &Map::new(),
        )
        .expect("a re-check leaves known Models selectable, as list_providers lists them");
    }

    #[test]
    fn spawn_arguments_are_read_as_their_schema_gives_them() {
        let arguments = |value| options(value);
        let read = SpawnArguments::read(
            BrokerProfile::CONFINED,
            &arguments(json!({
                "provider": "codex",
                "model": "runs",
                "name": "Researcher",
                "description": "",
                "prompt": "Map the seams.",
            })),
        )
        .expect("every required argument is given");
        assert_eq!(read.options, Map::new(), "options may be left out");
        assert_eq!(read.description, "", "and a description may be empty");
        assert_eq!(read.worktree, None, "and a Worktree too");

        let read = SpawnArguments::read(
            BrokerProfile::CONFINED,
            &arguments(json!({
                "provider": "codex",
                "model": "runs",
                "name": "Researcher",
                "description": "",
                "prompt": "Map the seams.",
                "worktree": "impl-936",
            })),
        )
        .expect("a Worktree may be named");
        assert_eq!(read.worktree.as_deref(), Some("impl-936"));

        for (value, says) in [
            (
                json!({ "model": "runs", "name": "R", "description": "", "prompt": "p" }),
                "needs `provider`",
            ),
            (
                json!({ "provider": 7, "model": "runs", "name": "R", "description": "", "prompt": "p" }),
                "`provider` must be a string",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": " ", "description": "", "prompt": "p" }),
                "`name` is empty",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "\n" }),
                "`prompt` is empty",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "options": [] }),
                "`options` must be an object",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "cwd": "/" }),
                "takes no argument `cwd`",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "worktree": 7 }),
                "`worktree` must be a string",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "worktree": " " }),
                "`worktree` is empty",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "worktree": "Impl-936" }),
                "`Impl-936` is not; retry with `impl-936`",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "worktree": "fix-the-parser" }),
                "retry with `fix-parser`",
            ),
            (
                json!({ "provider": "codex", "model": "runs", "name": "R", "description": "", "prompt": "p", "worktree": "feature/impl-936" }),
                "retry with `feature-impl-936`",
            ),
        ] {
            let refusal = SpawnArguments::read(BrokerProfile::CONFINED, &arguments(value))
                .expect_err("the arguments are refused")
                .to_string();
            assert!(refusal.contains(says), "{says:?} is said in {refusal:?}");
        }
    }

    #[test]
    fn a_subagent_report_sends_its_agent_to_the_tool_that_reads_the_whole_message() {
        use crate::provider::{SubagentReport, SubagentReportOutcome};
        let subagent = SessionId::new();
        let long = "a".repeat(SubagentReport::EXCERPT_CHARS + 1);
        let report = SubagentReport::new(
            subagent,
            "Researcher",
            SubagentReportOutcome::Completed,
            Some(1_000),
            Some(&long),
            None,
        )
        .to_string();
        let read = BrokerTool::ReadSubagent.name();
        let send = BrokerTool::SendToSubagent.name();
        assert!(
            report.contains(&format!(
                "Its session_id is {subagent}, which {read} and {send} take."
            )),
            "the Report names the id the Broker's read and send take: {report}"
        );
        assert!(
            report.ends_with(&format!("{read} gives the whole message.]")),
            "and, cut short, where the rest is: {report}"
        );
    }

    #[test]
    fn a_sidekick_report_sends_its_sidekick_to_the_tools_that_read_and_answer_the_session() {
        use crate::protocol::{Outlook, SessionReference};
        use crate::provider::{
            SidekickIntervention, SidekickReport, SidekickReportSubject, SidekickTurnOutcome,
        };
        let session = SessionReference::new(Outlook::Local, SessionId::new());
        let subject = SidekickReportSubject {
            session: session.clone(),
            title: "Fix the flaky test".to_owned(),
            subagent: None,
        };
        let read = BrokerTool::ReadSession.name();
        let answer = BrokerTool::AnswerQuestionnaire.name();
        let long = "a".repeat(SidekickReport::EXCERPT_CHARS + 1);
        let settled = SidekickReport::turn_settled(
            subject.clone(),
            SidekickTurnOutcome::Completed,
            Some(1_000),
            None,
            Some(("1.2".parse().expect("an entry number"), &long)),
        )
        .to_string();
        assert!(
            settled.contains(&format!(
                "Its session_id is {}, which {read} takes.",
                session.session_id
            )),
            "the Report names the id the Sidekick's read takes: {settled}"
        );
        assert!(
            settled.ends_with(&format!(
                "{read} with item \"1.2\" gives the whole Message.]"
            )),
            "and, cut short, the item that reads the rest: {settled}"
        );
        let asked = SidekickReport::intervention_owed(subject, SidekickIntervention::Questionnaire)
            .to_string();
        assert!(
            asked.contains(&format!(
                "{read} gives its Questions, and {answer} answers it."
            )),
            "a Questionnaire is read and answered by the Sidekick's own Tools: {asked}"
        );
    }

    #[test]
    fn the_read_description_names_every_status_a_subagent_may_stand_at() {
        for status in [
            TurnStatus::Active,
            TurnStatus::Completed,
            TurnStatus::Failed,
            TurnStatus::Interrupted,
        ] {
            let spelled = serde_json::to_value(SubagentStatus::from(status))
                .expect("a status serializes")
                .to_string();
            assert!(
                READ_SUBAGENT_DESCRIPTION.contains(&spelled),
                "read_subagent's description names {spelled}"
            );
        }
        for field in ["session_id", "status", "duration_ms", "message"] {
            assert!(
                READ_SUBAGENT_DESCRIPTION.contains(&format!("\"{field}\"")),
                "read_subagent's description gives the shape of {field}"
            );
        }
    }

    #[test]
    fn a_read_names_its_subagent_by_the_id_spawn_answered_with() {
        let id = SessionId::new();
        assert_eq!(
            named_subagent(
                BrokerTool::ReadSubagent,
                &options(json!({ "id": id })),
                &["id"]
            ),
            Ok(id)
        );
        for (arguments, says) in [
            (json!({}), "read_subagent needs `id`"),
            (json!({ "id": null }), "read_subagent needs `id`"),
            (json!({ "id": 7 }), "`id` must be the session_id"),
            (json!({ "id": "Researcher" }), "`id` must be the session_id"),
            (
                json!({ "id": id, "tail": 3 }),
                "read_subagent takes no argument `tail`; it takes `id`.",
            ),
        ] {
            let refusal = named_subagent(BrokerTool::ReadSubagent, &options(arguments), &["id"])
                .expect_err("the arguments are refused")
                .to_string();
            assert!(refusal.contains(says), "{says:?} is said in {refusal:?}");
        }
    }

    #[test]
    fn spawn_subagents_schema_requires_what_its_description_says_it_takes() {
        for profile in PROFILES {
            let schema = BrokerTool::SpawnSubagent.input_schema(profile);
            let described = BrokerTool::SpawnSubagent.description(profile);
            let properties = schema["properties"]
                .as_object()
                .expect("the schema names its properties");
            let mut takes = properties.keys().map(String::as_str).collect::<Vec<_>>();
            takes.sort_unstable();
            let mut read = SpawnArguments::takes(profile);
            read.sort_unstable();
            assert_eq!(takes, read, "{profile:?} is shown what it may give");
            for argument in read {
                assert!(
                    described.contains(&format!("\"{argument}\"")),
                    "the description says what {argument} is: {described}"
                );
            }
            assert_eq!(schema["additionalProperties"], json!(false));
            assert_eq!(
                schema["required"],
                json!(["provider", "model", "name", "description", "prompt"]),
                "a worktree, a directory and an origin are the spawn's to name or leave out"
            );
            assert!(
                properties["worktree"]["description"]
                    .as_str()
                    .is_some_and(|said| said.starts_with("Optionally")),
                "and its schema says so"
            );
            for said in [
                "Optionally \"worktree\"",
                "which the subagent then shares as it stands",
                "which Shaman checks out there again",
                "Left out, the subagent works in the same directory and checkout as you",
                "\"outcome\" is \"created\", \"reused\" or \"recovered\"",
                "\"branch\" is null where the worktree stands at no branch",
                "If you meant a fresh worktree and \"outcome\" is not \"created\", the name was \
                 taken",
                "where its branch is checked out elsewhere, saying where",
            ] {
                assert!(
                    described.contains(said),
                    "the description says {said:?}: {described}"
                );
            }
        }
        assert!(
            BrokerTool::SpawnSubagent
                .description(BrokerProfile::CONFINED)
                .contains(
                    "Shaman makes it now on a new branch from the commit your HEAD stands at"
                )
        );
    }

    /// A `directory` is an absolute path in any syntax Shaman runs on, or
    /// one beginning with `~`, kept as written for the Server it names to
    /// read; and an `origin` comes with one, naming one Remote.
    #[test]
    fn a_spawns_directory_is_absolute_and_an_origin_needs_one() {
        let base = json!({
            "provider": "codex",
            "model": "runs",
            "name": "R",
            "description": "",
            "prompt": "p",
        });
        let with = |more: Value| {
            let mut arguments = base.clone();
            for (key, value) in more.as_object().expect("an object") {
                arguments[key] = value.clone();
            }
            options(arguments)
        };
        for written in [
            "/srv/work",
            "~",
            "~/src/atlas",
            r"C:\Users\ada\atlas",
            "D:/atlas",
            r"\\share\atlas",
        ] {
            let read = SpawnArguments::read(
                BrokerProfile::REACHING,
                &with(json!({ "directory": written })),
            )
            .expect("an absolute path is taken");
            assert_eq!(read.directory.as_deref(), Some(written));
            assert_eq!(read.origin, None);
        }
        for (more, says) in [
            (
                json!({ "directory": "src/atlas" }),
                "`src/atlas` is relative",
            ),
            (json!({ "directory": "./atlas" }), "is relative"),
            (json!({ "directory": "" }), "`directory` is empty"),
            (json!({ "directory": 7 }), "`directory` must be a string"),
            (
                json!({ "origin": "workstation" }),
                "needs `directory` beside `origin`",
            ),
            (
                json!({ "origin": "everywhere", "directory": "/srv" }),
                "`everywhere` names no one server",
            ),
        ] {
            let refused = SpawnArguments::read(BrokerProfile::REACHING, &with(more))
                .expect_err("refused")
                .to_string();
            assert!(refused.contains(says), "{says:?} is said in {refused:?}");
        }
        let read = SpawnArguments::read(
            BrokerProfile::REACHING,
            &with(json!({ "origin": " workstation ", "directory": "/srv/work" })),
        )
        .expect("a Remote is named with a directory there");
        assert_eq!(read.origin.as_deref(), Some("workstation"));

        let refused = |profile, more| {
            SpawnArguments::read(profile, &with(more))
                .expect_err("refused")
                .to_string()
        };
        assert!(
            refused(BrokerProfile::CONFINED, json!({ "directory": "/srv/work" }))
                .contains("broker.crossWorkspaceSubagents"),
            "a caller the Setting keeps home is told why"
        );
        assert!(
            refused(BrokerProfile::CONFINED, json!({ "origin": "workstation" }))
                .contains("takes no `origin` from you"),
        );
        assert!(
            refused(
                BrokerProfile::PEERS,
                json!({ "origin": "workstation", "directory": "/srv" })
            )
            .contains("spawned from another machine"),
            "a Peer's Subagent reaches no Remote, whatever the Setting holds"
        );
        assert!(
            SpawnArguments::read(
                BrokerProfile::PEERS,
                &with(json!({ "directory": "/srv/work" }))
            )
            .is_ok(),
            "though it reaches this server's directories while the Setting is on"
        );
    }

    #[test]
    fn send_arguments_are_read_as_their_schema_gives_them() {
        let id = SessionId::new();
        assert_eq!(
            SendArguments::read(&options(json!({ "id": id, "message": "Go on." }))),
            Ok(SendArguments {
                inactivity_timeout_seconds: None,
                id,
                message: "Go on.".to_owned(),
                summary: None,
                delivery: DeliveryMode::Steer,
            }),
            "a message left without a delivery steers a Subagent at work"
        );
        assert_eq!(
            SendArguments::read(&options(json!({
                "id": id,
                "message": "Go on.",
                "summary": " Carry on with the survey ",
            }))),
            Ok(SendArguments {
                inactivity_timeout_seconds: None,
                id,
                message: "Go on.".to_owned(),
                summary: Some("Carry on with the survey".to_owned()),
                delivery: DeliveryMode::Steer,
            }),
            "a summary is read trimmed"
        );
        for value in [
            json!({ "id": id, "message": "Go on.", "summary": null }),
            json!({ "id": id, "message": "Go on.", "summary": " \n" }),
        ] {
            assert_eq!(
                SendArguments::read(&options(value.clone())),
                Ok(SendArguments {
                    inactivity_timeout_seconds: None,
                    id,
                    message: "Go on.".to_owned(),
                    summary: None,
                    delivery: DeliveryMode::Steer,
                }),
                "a summary that says nothing is none: {value}"
            );
        }
        for (spelled, delivery) in [
            ("steer", DeliveryMode::Steer),
            ("queue", DeliveryMode::Queue),
        ] {
            assert_eq!(
                SendArguments::read(&options(json!({
                    "id": id,
                    "message": "Go on.",
                    "delivery": spelled,
                })))
                .map(|send| send.delivery),
                Ok(delivery),
                "a delivery is read as it is spelled: {spelled}"
            );
        }
        assert_eq!(
            BrokerTool::SendToSubagent.input_schema(BrokerProfile::new(BrokerRole::Agent, false))["properties"]
                ["delivery"]["enum"],
            json!(["steer", "queue"]),
            "the schema spells every delivery a call may name"
        );

        for (value, says) in [
            (
                json!({ "message": "Go on." }),
                "send_to_subagent needs `id`",
            ),
            (json!({ "id": id }), "send_to_subagent needs `message`"),
            (
                json!({ "id": id, "message": 7 }),
                "`message` must be a string",
            ),
            (json!({ "id": id, "message": " \n" }), "`message` is empty"),
            (
                json!({ "id": "Researcher", "message": "Go on." }),
                "`id` must be the session_id",
            ),
            (
                json!({ "id": id, "message": "Go on.", "summary": ["Go", "on"] }),
                "`summary` must be a string",
            ),
            (
                json!({ "id": id, "message": "Go on.", "urgent": true }),
                "send_to_subagent takes no argument `urgent`; it takes `id`, `message`, \
                 `summary`, `delivery`, `inactivity_timeout_seconds`.",
            ),
            (
                json!({ "id": id, "message": "Go on.", "delivery": "later" }),
                "`delivery` is \"steer\" or \"queue\", not \"later\"",
            ),
            (
                json!({ "id": id, "message": "Go on.", "delivery": true }),
                "`delivery` is \"steer\" or \"queue\"",
            ),
        ] {
            let refusal = SendArguments::read(&options(value))
                .expect_err("the arguments are refused")
                .to_string();
            assert!(refusal.contains(says), "{says:?} is said in {refusal:?}");
        }
    }

    #[test]
    fn wait_arguments_name_the_subagents_to_wait_on_and_keep_a_bounded_timeout() {
        let (first, second) = (SessionId::new(), SessionId::new());
        let read = |value| WaitArguments::read(&options(value));
        for (value, ids, timeout_seconds) in [
            (json!({}), None, 60),
            (json!({ "ids": null, "timeout_seconds": null }), None, 60),
            (json!({ "ids": [] }), None, 60),
            (
                json!({ "ids": [first, second, first], "timeout_seconds": 5 }),
                Some(vec![first, second]),
                10,
            ),
            (json!({ "timeout_seconds": 1e9 }), None, 600),
            (json!({ "timeout_seconds": 120.2 }), None, 120),
        ] {
            assert_eq!(
                read(value.clone()),
                Ok(WaitArguments {
                    ids: ids.clone(),
                    timeout_seconds,
                }),
                "{value}"
            );
        }
        for (value, says) in [
            (
                json!({ "ids": first }),
                "`ids` must be a list of the session_ids",
            ),
            (json!({ "ids": [7] }), "7 is not a session_id"),
            (
                json!({ "timeout_seconds": "a minute" }),
                "`timeout_seconds` must be a number of seconds, from 10 to 600",
            ),
            (
                json!({ "until": "settled" }),
                "wait_subagents takes no argument `until`; it takes `ids`, `timeout_seconds`.",
            ),
        ] {
            let refusal = read(value)
                .expect_err("the arguments are refused")
                .to_string();
            assert!(refusal.contains(says), "{says:?} is said in {refusal:?}");
        }
    }

    #[test]
    fn send_and_wait_describe_what_they_take_and_the_shape_they_answer_with() {
        for (tool, description, takes, answers_with) in [
            (
                BrokerTool::SendToSubagent,
                SEND_TO_SUBAGENT_DESCRIPTION,
                &SendArguments::TAKES[..],
                &["session_id", "delivered"][..],
            ),
            (
                BrokerTool::WaitSubagents,
                WAIT_SUBAGENTS_DESCRIPTION,
                &WaitArguments::TAKES[..],
                &[
                    "settled",
                    "timed_out",
                    "timeout_seconds",
                    "reason",
                    "session_id",
                    "status",
                    "duration_ms",
                    "message",
                ][..],
            ),
        ] {
            let schema = tool.input_schema(BrokerProfile::CONFINED);
            for argument in takes {
                assert!(
                    schema["properties"]
                        .as_object()
                        .is_some_and(|properties| properties.contains_key(*argument)),
                    "{} takes {argument}",
                    tool.name()
                );
                assert!(
                    description.contains(&format!("\"{argument}\"")),
                    "{} says what {argument} is",
                    tool.name()
                );
            }
            for field in answers_with {
                assert!(
                    description.contains(&format!("\"{field}\"")),
                    "{} gives the shape of {field}",
                    tool.name()
                );
            }
            assert_eq!(schema["additionalProperties"], json!(false));
        }
        for delivered in [Delivered::Resumed, Delivered::Steered, Delivered::Queued] {
            let spelled = serde_json::to_value(delivered)
                .expect("a delivery serializes")
                .to_string();
            assert!(
                SEND_TO_SUBAGENT_DESCRIPTION.contains(&spelled),
                "send_to_subagent's description names {spelled}"
            );
        }
        assert_eq!(
            BrokerTool::SendToSubagent.input_schema(BrokerProfile::CONFINED)["required"],
            json!(SendArguments::REQUIRED),
            "a send must name the Subagent and the message; its summary may be left out"
        );
        assert!(
            SendArguments::REQUIRED
                .iter()
                .all(|argument| SendArguments::TAKES.contains(argument)),
            "and everything a send must name, it takes"
        );
        assert_eq!(
            BrokerTool::WaitSubagents
                .input_schema(BrokerProfile::CONFINED)
                .get("required"),
            None,
            "a wait may name nothing it takes"
        );
        assert!(!BrokerTool::SendToSubagent.is_read_only());
        assert!(
            BrokerTool::WaitSubagents.is_read_only(),
            "a wait changes nothing Shaman holds"
        );
    }

    #[test]
    fn a_subagent_out_of_reach_is_refused_saying_which_subagents_each_tool_reaches() {
        let subagent = SessionId::new();
        for (tool, says) in [
            (BrokerTool::ReadSubagent, "read_subagent reads only those."),
            (
                BrokerTool::SendToSubagent,
                "send_to_subagent sends only to those.",
            ),
            (
                BrokerTool::WaitSubagents,
                "wait_subagents waits only on those.",
            ),
        ] {
            let refusal =
                unreachable_refusal(tool, BrokeredReadError::NotBrokeredBeneathCaller, subagent)
                    .to_string();
            assert!(
                refusal.starts_with(&format!(
                    "`{subagent}` is not a Subagent spawned with spawn_subagent by you or by a \
                     Subagent beneath you; "
                )) && refusal.ends_with(says),
                "{refusal}"
            );
        }
    }

    /// A cap is refused in words naming the Setting that pins it — one the
    /// schema declares, so the Agent may send the user straight to it — and
    /// read naturally at a cap of one.
    #[test]
    fn a_spawn_past_a_cap_is_refused_naming_the_setting_that_pins_it() {
        let depth = spawn_refusal(BrokeredSpawnRefusal::Capped(BrokeredSpawnCap::Depth {
            max_depth: 1,
            depth: 2,
        }))
        .to_string();
        assert_eq!(
            depth,
            "Shaman's Broker lets Subagents stand at most 1 Session deep, counting the top-level \
             Session as the first (`broker.maxDepth`), and one spawned here would stand 2 deep, \
             so nothing was spawned. Do this work yourself, or ask the user to raise the Setting."
        );
        let concurrency = spawn_refusal(BrokeredSpawnRefusal::Capped(
            BrokeredSpawnCap::Concurrency {
                max_concurrent_subagents: 1,
                working: 1,
            },
        ))
        .to_string();
        assert_eq!(
            concurrency,
            "Shaman's Broker lets at most 1 brokered Subagent work at once beneath a top-level \
             Session (`broker.maxConcurrentSubagents`), and 1 is working now, so nothing was \
             spawned. Call wait_subagents to wait for one to settle, or ask the user to raise the \
             Setting."
        );
        assert!(
            concurrency.contains(BrokerTool::WaitSubagents.name()),
            "the Agent is sent to the Tool that waits for room"
        );
        let resume = send_refusal(
            BrokeredSendRefusal::Capped(BrokeredSpawnCap::Concurrency {
                max_concurrent_subagents: 2,
                working: 3,
            }),
            SessionId::new(),
        )
        .to_string();
        assert!(
            resume.contains(
                "and 3 are working now, so the Subagent was not resumed. Call wait_subagents"
            ),
            "a resume past the cap says it did not resume: {resume}"
        );
        for (refusal, key) in [
            (&depth, "broker.maxDepth"),
            (&concurrency, "broker.maxConcurrentSubagents"),
        ] {
            assert!(refusal.contains(&format!("`{key}`")), "{refusal}");
            assert!(
                crate::protocol::settings::SCHEMA
                    .iter()
                    .any(|descriptor| descriptor.key == key),
                "the refusal names {key}, which the schema declares"
            );
        }
        assert_eq!(
            spawn_refusal(BrokeredSpawnRefusal::Refused("Not today.".to_owned())).to_string(),
            "Not today.",
            "any other refusal is passed on in the words it came in"
        );
    }
}
