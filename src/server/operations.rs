//! The acts on Sessions: preparing a Worktree for a Session about to begin,
//! beginning a Session, admitting a Prompt to one, interrupting it, settling
//! and unsettling it, Moving it, and answering its Questionnaire.
//!
//! Each act is one operation, decided here rather than in the route that
//! receives it, so anything that performs an act — a Client through the
//! Session API, or a Sidekick through the Broker — performs exactly the same
//! one. An operation needs no request to call: it takes the act's own terms,
//! brings the Session it acts on into memory as the Session API's hydration
//! boundary would, and answers a typed outcome or a typed refusal, which the
//! HTTP handlers and the Broker's Tools only shape into their answers. A
//! refusal says why in one sentence of its own, so a Client's reader and a
//! Sidekick are told the same thing.
//!
//! An act may name its author: who performs it on the user's behalf, where
//! the user does not perform it themselves. A Sidekick's act on a Session of
//! the Sidekick Workspace — its own included — is refused here, where every
//! act passes, and so is a Sidekick's beginning of a Session there, so no
//! Sidekick sets another to work however it asks (ADR 0043); reading such a
//! Session is no act and is never refused. The one exception is a Session
//! standing beneath the acting Sidekick's own: one of its Subagents, its own
//! work wherever it stands, which it may interrupt, answer for and Move. No
//! Subagent's Session is settled or unsettled, whoever asks. Nothing records
//! that a Sidekick acted: the Session acted on stands in no tree of the
//! Sidekick's but where it is the Sidekick's own Subagent.
//!
//! A Sidekick that sends a Session a Prompt, or answers its Questionnaire, is
//! owed Sidekick Reports of the work that act set going — but for an Answer
//! within its own tree, whose work its Subagent Reports tell it of: held in memory
//! rather than stored, owed for those acts alone and only until their work
//! settles, and taken by the store in the very step that lands the act — the
//! admission, the Answer's delivery — so no Turn can settle, nor any
//! Intervention come, between the act and its being owed, and an act that
//! does not land owes nothing.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use tokio::sync::watch;

use super::LandingAgentSelectionStore;
use super::landing_memory::LandingMemoryStore;
use super::registry_standing::RegistryStanding;
use super::root_discovery::RootDiscovery;
use crate::attachments::{AttachmentStore, BindingRefusal, PromptAttachmentError};
use crate::memories::MemoryStore;
use crate::model_catalog::ModelCatalogService;
use crate::protocol::{
    Activity, AdmitPromptRequest, AgentSelection, AttachmentDescriptor, Author,
    CreateSessionRequest, InitialPrompt, InterruptOutcome, PrepareCheckoutRequest,
    PrepareCheckoutResult, Prompt, PromptAdmission, PromptId, ProviderId, Questionnaire,
    QuestionnaireId, QuestionnaireOutcome, QuestionnaireSubmission, SessionId, SessionSnapshot,
    SessionSummary, SettingsSnapshot, SkillCatalogRequest, SkillCatalogStatus, SkillPromptDelivery,
    TurnStatus,
};
use crate::provider::{AcpInstalls, ProviderOrchestrator, ProviderRegistry, SessionInterruption};
use crate::questionnaire::AnswerMismatch;
use crate::sessions::{
    AdmitPromptError, ApprovalPostureUpdate, CreateSessionError, Derivation, InUse,
    InterruptSessionError, IssueLinkError, OwnerInUse, PastCeiling, PeerBeginning, PeerSelection,
    PromotionCandidate, PromptAdmissionDisposition, PromptMutationError, ProposalRefusal,
    SessionStore, SetTitleError, SettleSessionError, StoreOutcome,
};
use crate::sidekick::SidekickWorkspace;
use crate::skill_catalog::{SkillCatalogError, SkillCatalogService};
use crate::source_control::{PreparationStore, SourceControlService};
use crate::storage::StorageError;

mod acts_at;
mod clones;
mod forge_at;
mod issue_links;
mod memories;
mod origins;
mod provider_detection;
mod provider_inventory;
mod provider_removals;
mod pull_request_reads;
mod registry_installs;
mod remote_following;
mod remote_subagents;
mod session_moves;
mod settings;
mod subagent_worktrees;
mod workspace_listings;
mod workspaces;

pub(crate) use acts_at::ActRefusal;
pub(crate) use clones::{CloneRefusal, CloneRoots, DetachedClones, WorkspaceCloning};
pub(crate) use origins::{
    Gathered, OriginRefusal, Origins, Refusal, RemoteActRefusal, RemoteReach, SessionReadRefusal,
    SilentRemote, WorkspaceListingChanges,
};
pub(crate) use provider_detection::ProviderDetection;
pub(crate) use provider_inventory::ManualDefined;
pub(crate) use provider_removals::ProviderRemovals;
pub(crate) use registry_installs::RegistryRefusal;
pub(crate) use remote_following::RemoteFollowing;
pub(crate) use remote_subagents::{
    RemoteSendRefusal, RemoteSpawnAsk, RemoteSpawnRefusal, RemoteStopOutcome,
    RemoteSubagentTimings, RemoteSubagents,
};
pub(crate) use session_moves::{MoveRefusal, retire_landed_move_intents};
pub(crate) use settings::{ServingNotAdopted, SettingChanged, SettingsAdoption};
pub(crate) use subagent_worktrees::{
    SubagentDirectoryRefusal, SubagentWorktree, SubagentWorktreeRefusal,
};
pub(crate) use workspaces::DescriptionRefusal;

/// What a Sidekick is told, and a Client's reader would be, of an act it sent
/// to a Session of the Sidekick Workspace that it may not perform: one on a
/// Session not standing beneath its own.
const SIDEKICK_WORKSPACE_REFUSAL: &str = "The session belongs to the sidekick workspace or stands \
     beneath another sidekick, and a sidekick acts on such a session only where it stands beneath \
     its own, though it may read any session.";

/// What every refusal says of a Session this Server does not hold.
const SESSION_NOT_FOUND: &str = "The Session does not exist on this Shaman server.";

/// What every refusal says when the Server's own storage failed it.
const STORAGE_FAILED: &str = "Shaman's own storage failed, so nothing was done; its Log says how.";

/// Why a Prompt was refused, whether it was to begin a Session or to be
/// admitted to one. Beginning a Session is refused with
/// [`Self::AgentSelection`], [`Self::RepositoryMetadata`]
/// or [`Self::RepositoryLabels`] and never with [`Self::SessionNotFound`], [`Self::SubagentSession`] or
/// [`Self::SidekickWorkspace`]; admitting a Prompt the other way round.
#[derive(Debug)]
pub(crate) enum PromptRefusal {
    /// An issue the Session was to begin from cannot be linked to it.
    IssueLink(IssueLinkError),
    /// The Session the Prompt was sent to does not exist on this Server.
    SessionNotFound,
    /// The Session the Prompt was sent to is a Subagent's, which is offered
    /// Delegations rather than Prompts.
    SubagentSession,
    /// The Prompt has no text but whitespace.
    EmptyPrompt,
    /// The Prompt's identity is already another Prompt's, or the same
    /// Prompt's with other content or admission metadata.
    PromptConflict,
    /// The Prompt's Attachment bindings cannot stand.
    Attachment(BindingRefusal),
    /// A Skill the Prompt invokes cannot be invoked where it would run.
    Skill(SkillCatalogError),
    /// The Agent Selection a Session was asked to begin with cannot be run
    /// here.
    AgentSelection(AgentSelectionRefusal),
    /// The Approval Posture a Session was asked to begin under names a kind or
    /// value this Server does not know.
    UnknownApprovalPosture,
    /// The Approval Posture a Session was asked to begin under belongs to a
    /// different Provider than the Session's.
    ApprovalPostureProviderConflict,
    /// The Session has no enabled Provider to hold the Approval Posture it was
    /// asked to begin under.
    ApprovalPostureProviderUnavailable,
    /// The Execution Directory, its Worktree, or the Worktree's preparation
    /// cannot take the Prompt now, for the reason given.
    InvalidWorkspace(String),
    /// The directory a Session was asked to begin in is a Repository's own
    /// metadata — a bare Repository's root among them — rather than a working
    /// copy, so no Session can work there; one of its Worktrees can, or a new
    /// one prepared for the Session.
    RepositoryMetadata,
    /// The presented roots of this Server's Workspaces could not be brought up
    /// to date before the Session was recorded among them.
    RepositoryLabels(String),
    /// A Sidekick sent the Prompt to a Session of the Sidekick Workspace.
    SidekickWorkspace,
    /// It would have work run past the asking Peer's Posture Ceiling.
    PastCeiling(PastCeiling),
    /// The Server's own storage failed it; the Log says how.
    Storage,
}

impl std::fmt::Display for PromptRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionNotFound => formatter.write_str(SESSION_NOT_FOUND),
            Self::SubagentSession => formatter.write_str(
                "A Subagent's Session refuses Prompts; it is sent Delegations by the Agent that \
                 delegated to it.",
            ),
            Self::EmptyPrompt => {
                formatter.write_str("A Prompt must contain text other than whitespace.")
            }
            Self::PromptConflict => formatter.write_str(
                "The Prompt's identity is already another Prompt's, or the same Prompt's with \
                 other content or admission metadata.",
            ),
            Self::Attachment(refusal) => formatter.write_str(&refusal.message()),
            Self::Skill(error) => write!(formatter, "{error}"),
            Self::AgentSelection(refusal) => write!(formatter, "{refusal}"),
            Self::UnknownApprovalPosture => formatter.write_str(crate::protocol::TOO_OLD_FOR_THIS),
            Self::ApprovalPostureProviderConflict => {
                formatter.write_str("Approval posture belongs to another provider")
            }
            Self::ApprovalPostureProviderUnavailable => {
                formatter.write_str("Session has no provider for this approval posture")
            }
            Self::InvalidWorkspace(reason) | Self::RepositoryLabels(reason) => {
                formatter.write_str(reason)
            }
            Self::RepositoryMetadata => formatter.write_str(
                "The directory is a Repository's own metadata rather than a working copy, so no \
                 Session can work there; begin in one of its Worktrees, or ask for a new one.",
            ),
            Self::SidekickWorkspace => formatter.write_str(SIDEKICK_WORKSPACE_REFUSAL),
            Self::PastCeiling(past) => write!(formatter, "{past}"),
            Self::Storage => formatter.write_str(STORAGE_FAILED),
            Self::IssueLink(refusal) => formatter.write_str(&refusal.message()),
        }
    }
}

/// Why an Agent Selection cannot be run on this Server.
#[derive(Debug)]
pub(crate) enum AgentSelectionRefusal {
    /// It names a Provider this Server does not host.
    ProviderNotHosted,
    /// Its Model or Model Options are not ones its Provider offers, for the
    /// reason given.
    Invalid(String),
}

impl std::fmt::Display for AgentSelectionRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProviderNotHosted => formatter.write_str(
                "The Agent Selection names a Provider this Shaman server does not host.",
            ),
            Self::Invalid(reason) => write!(formatter, "Agent Selection is invalid: {reason}"),
        }
    }
}

/// Why interrupting a Session was refused.
#[derive(Debug)]
pub(crate) enum InterruptRefusal {
    /// The Session does not exist on this Server.
    SessionNotFound,
    /// Nothing below the Session is running: no active Turn, no working
    /// Subagent, and no live Watch anywhere in its subtree.
    NothingToInterrupt,
    /// The interrupt named a Subagent's Session whose Provider offers no
    /// per-Subagent stop.
    SubagentStopUnsupported,
    /// The Provider did not take the interrupt, for the reason given.
    ProviderFailure(String),
    /// A Sidekick sent the interrupt to a Session of the Sidekick Workspace.
    SidekickWorkspace,
    /// The Server's own storage failed it; the Log says how.
    Storage,
}

impl std::fmt::Display for InterruptRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionNotFound => formatter.write_str(SESSION_NOT_FOUND),
            Self::NothingToInterrupt => formatter.write_str(
                "The Session has no active Turn, no working Subagent, and no live Watch, so \
                 there is nothing to interrupt.",
            ),
            Self::SubagentStopUnsupported => formatter.write_str(
                "The Subagent's Provider offers no per-Subagent stop, so it cannot be stopped on \
                 its own.",
            ),
            Self::ProviderFailure(reason) => {
                write!(
                    formatter,
                    "The Provider did not take the interrupt: {reason}"
                )
            }
            Self::SidekickWorkspace => formatter.write_str(SIDEKICK_WORKSPACE_REFUSAL),
            Self::Storage => formatter.write_str(STORAGE_FAILED),
        }
    }
}

/// Why settling or unsettling a Session was refused.
#[derive(Debug)]
pub(crate) enum SettleRefusal {
    /// The Session does not exist on this Server.
    SessionNotFound,
    /// A Sidekick sent the act to a Session of the Sidekick Workspace.
    SidekickWorkspace,
    /// The Session is a Subagent's, which stands with the Session it works
    /// beneath and is never set aside or brought back on its own.
    SubagentSession,
    /// The Server's own storage failed it; the Log says how.
    Storage,
}

impl std::fmt::Display for SettleRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::SessionNotFound => SESSION_NOT_FOUND,
            Self::SidekickWorkspace => SIDEKICK_WORKSPACE_REFUSAL,
            Self::SubagentSession => {
                "A subagent's session is never settled or unsettled on its own; it stands with \
                 the session it works beneath."
            }
            Self::Storage => STORAGE_FAILED,
        })
    }
}

/// Why preparing a Worktree for a Session about to begin was refused before
/// any preparation was recorded.
#[derive(Debug)]
pub(crate) enum PreparationRefusal {
    /// No Worktree can be prepared from the source asked for, for the reason
    /// given.
    Invalid(String),
}

impl std::fmt::Display for PreparationRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Invalid(reason) => reason,
        })
    }
}

/// Why answering — or declining — a Questionnaire was refused.
#[derive(Debug)]
pub(crate) enum AnswerRefusal {
    /// The Session does not exist on this Server.
    SessionNotFound,
    /// A Sidekick sent the Answer to a Session of the Sidekick Workspace.
    SidekickWorkspace,
    /// The Session holds no Questionnaire of the identity named.
    QuestionnaireNotFound,
    /// The Questionnaire no longer waits on an Answer, having come to stand
    /// as the outcome given.
    Closed(QuestionnaireOutcome),
    /// The Answer does not fit the Questionnaire, as the mismatch says.
    Mismatch(AnswerMismatch),
    /// The Provider refused the Answer, and the Questionnaire waits on one
    /// still.
    NotDelivered,
    /// The Answer did not reach the Questionnaire, or its delivery could not
    /// be confirmed, for the reason given.
    SubmissionFailed(String),
    /// The Server's own storage failed it; the Log says how.
    Storage,
}

impl std::fmt::Display for AnswerRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionNotFound => formatter.write_str(SESSION_NOT_FOUND),
            Self::SidekickWorkspace => formatter.write_str(SIDEKICK_WORKSPACE_REFUSAL),
            Self::QuestionnaireNotFound => formatter.write_str(
                "The Session holds no Questionnaire with that id, so there is nothing to answer.",
            ),
            Self::Closed(outcome) => formatter.write_str(match outcome {
                QuestionnaireOutcome::Answered => {
                    "The Questionnaire has already been answered, so it takes no other Answer."
                }
                QuestionnaireOutcome::Declined => {
                    "The Questionnaire has already been declined, so it takes no Answer."
                }
                QuestionnaireOutcome::Submitting => {
                    "An Answer to the Questionnaire is already on its way to the Agent, so it \
                     takes no other."
                }
                QuestionnaireOutcome::DeliveryUncertain => {
                    "Whether an Answer already sent reached the Agent is uncertain, so the \
                     Questionnaire takes no other."
                }
                QuestionnaireOutcome::Withdrawn => {
                    "The Agent withdrew the Questionnaire, so it takes no Answer."
                }
                QuestionnaireOutcome::TurnEnded => {
                    "The Turn that asked the Questionnaire has ended, so it takes no Answer."
                }
                QuestionnaireOutcome::Unavailable => {
                    "The Questionnaire is no longer live with its Provider, so it takes no Answer."
                }
                QuestionnaireOutcome::Pending | QuestionnaireOutcome::SubmissionRejected => {
                    "The Questionnaire takes no Answer now."
                }
                QuestionnaireOutcome::Unknown => "The Questionnaire takes no Answer now.",
            }),
            Self::Mismatch(mismatch) => write!(formatter, "{mismatch}"),
            Self::NotDelivered => formatter.write_str(
                "The Answer was not delivered: the Agent's Provider refused it, and the \
                 Questionnaire still waits on one, so it may be answered again.",
            ),
            Self::SubmissionFailed(reason) => {
                write!(formatter, "The Answer did not reach the Agent: {reason}")
            }
            Self::Storage => formatter.write_str(STORAGE_FAILED),
        }
    }
}

/// A Prompt admitted to a Session, and how it was admitted: `None` for a
/// retry that found it already admitted, which admits nothing again.
#[derive(Debug)]
pub(crate) struct AdmittedPrompt {
    pub(crate) prompt: Prompt,
    pub(crate) delivery: Option<PromptAdmission>,
}

/// The Server-side services the acts on Sessions are performed with.
#[derive(Clone)]
pub(crate) struct SessionOperations {
    sessions: SessionStore,
    providers: ProviderOrchestrator,
    source_control: SourceControlService,
    preparations: PreparationStore,
    /// What runs the orphan check for a Worktree a Move leaves.
    orphan_checks: super::reclaim::OrphanChecks,
    skill_catalog: SkillCatalogService,
    model_catalog: ModelCatalogService,
    attachments: AttachmentStore,
    /// What a Peer last chose for a Session it begins here.
    landing_agent_selection: LandingAgentSelectionStore,
    landing_memory: LandingMemoryStore,
    /// Derives a Session's Title, its Workspace's Icon where it has none, and
    /// a better name for the branch of a Managed Worktree just prepared for
    /// it, from its first Prompt, in the background and beside the first Turn
    /// rather than in front of it.
    derivation: Derivation,
    settings: watch::Receiver<SettingsSnapshot>,
    /// The Providers this server hosts now, the fixed ones first. Agent
    /// Selections normalize against this set rather than any single Provider
    /// identity, and each runtime says where it comes from, which says
    /// whether it is on where nothing pins it.
    registry: ProviderRegistry,
    /// Where taking a Provider away is judged against the Sessions on it.
    provider_removals: ProviderRemovals,
    /// What finds the ACP Providers installed on this machine; none for a
    /// Server built to host only what it is handed.
    provider_detection: Option<ProviderDetection>,
    checkout_skill_timeout: Duration,
    /// The home and the timeout a Sidekick's Clone of a Repository URL
    /// takes.
    cloning: WorkspaceCloning,
    /// Whose Sessions no Sidekick acts on.
    sidekick_workspace: SidekickWorkspace,
    /// This Server's home, which a Move's destination beginning with `~`
    /// is read beneath; none where the platform knows none.
    home: Option<PathBuf>,
    /// How what a Sidekick reads of a Remote is fetched through the Pairing.
    remotes: RemoteReach,
    /// Where a change of a Setting is written, and everything that adopts it.
    settings_adoption: SettingsAdoption,
    /// What this machine installed from the ACP Registry, and the Registry
    /// itself.
    acp_installs: AcpInstalls,
    /// What discovers the Repositories within the Workspace Roots into the
    /// Workspace Registry behind each listing of it.
    root_discovery: RootDiscovery,
    /// What keeps the Workspace Registry in step with the disk and the Roots
    /// behind each listing of it.
    registry_standing: RegistryStanding,
    /// The Workspace listing as this Server gives it, to whoever asks and to
    /// every Session catalog stream alike.
    workspace_listings: workspace_listings::WorkspaceListings,
    /// The Memories this Server keeps for its Sidekicks.
    memories: MemoryStore,
    /// The Remotes kept in view for the trees listing their Sessions.
    remote_following: RemoteFollowing,
    /// The brokered Subagents this Server's Sessions spawned on Remotes,
    /// driven from here (ADR-0095).
    remote_subagents: RemoteSubagents,
    /// The Issue Trackers a Session begun from issues reads them from
    /// (ADR-0110), and how long its beginning waits on them; none for a
    /// Server built without them.
    issues: Option<issue_links::IssueReads>,
    /// The Forge a Session begun on a pull request reads it of, and how long
    /// its beginning waits on it; none for a Server built without one.
    pull_requests: Option<pull_request_reads::PullRequestReads>,
}

impl SessionOperations {
    /// The Session store, for a test in the crate to set up what no route
    /// reaches as it would stand.
    #[cfg(test)]
    pub(crate) fn sessions(&self) -> &SessionStore {
        &self.sessions
    }
}

impl SessionOperations {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        sessions: SessionStore,
        providers: ProviderOrchestrator,
        source_control: SourceControlService,
        preparations: PreparationStore,
        orphan_checks: super::reclaim::OrphanChecks,
        skill_catalog: SkillCatalogService,
        model_catalog: ModelCatalogService,
        attachments: AttachmentStore,
        landing_agent_selection: LandingAgentSelectionStore,
        landing_memory: LandingMemoryStore,
        derivation: Derivation,
        settings: watch::Receiver<SettingsSnapshot>,
        registry: ProviderRegistry,
        checkout_skill_timeout: Duration,
        cloning: WorkspaceCloning,
        sidekick_workspace: SidekickWorkspace,
        home: Option<PathBuf>,
        remotes: RemoteReach,
        settings_adoption: SettingsAdoption,
        acp_installs: AcpInstalls,
        root_discovery: RootDiscovery,
        registry_standing: RegistryStanding,
        memories: MemoryStore,
        remote_following: RemoteFollowing,
        remote_subagents: RemoteSubagents,
    ) -> Self {
        let provider_removals = ProviderRemovals::new(registry.clone(), sessions.clone());
        Self {
            sessions,
            providers,
            source_control,
            preparations,
            orphan_checks,
            skill_catalog,
            model_catalog,
            attachments,
            landing_agent_selection,
            landing_memory,
            derivation,
            settings,
            provider_removals,
            provider_detection: None,
            registry,
            checkout_skill_timeout,
            cloning,
            sidekick_workspace,
            home,
            remotes,
            settings_adoption,
            acp_installs,
            root_discovery,
            registry_standing,
            workspace_listings: workspace_listings::WorkspaceListings::new(),
            memories,
            remote_following,
            remote_subagents,
            issues: None,
            pull_requests: None,
        }
    }

    /// Reads the pull request a Session is begun on of `forge`, its
    /// beginning waiting on it no longer than `budget`.
    pub(super) fn with_pull_requests(
        mut self,
        forge: crate::forge::Forge,
        budget: Duration,
    ) -> Self {
        self.pull_requests = Some(pull_request_reads::PullRequestReads { forge, budget });
        self
    }

    /// Reads the issues a Session is begun from or linked to through
    /// `trackers`, its beginning waiting on them no longer than `budget`.
    pub(super) fn with_issues(
        mut self,
        trackers: crate::issues::IssueTrackers,
        budget: Duration,
    ) -> Self {
        self.issues = Some(issue_links::IssueReads { trackers, budget });
        self
    }

    /// The Session store, for a test standing a Session in that no Provider
    /// runs.
    #[cfg(test)]
    pub(crate) fn session_store(&self) -> &SessionStore {
        &self.sessions
    }

    /// Finds the ACP Providers installed on the machine `detection` looks at,
    /// each time [`Self::rescan_detected_providers`] asks.
    pub(super) fn with_provider_detection(mut self, detection: ProviderDetection) -> Self {
        self.provider_detection = Some(detection);
        self
    }

    /// Looks at this machine again for the ACP Providers installed on it,
    /// starting none of them, as the Server does once it starts. A read of
    /// every Provider it hosts ([`Self::provider_inventory`]) calls this
    /// before it answers, so one installed or removed since is known without a
    /// restart; nothing else does.
    pub(crate) async fn rescan_detected_providers(&self) {
        if let Some(detection) = &self.provider_detection {
            detection.rescan().await;
        }
    }

    /// Begins a Session with its first Prompt, answering the Session made, or
    /// the one an earlier attempt at the same beginning already made.
    ///
    /// A beginning named by a Worktree preparation joins that preparation:
    /// it rejoins a Session the preparation already admitted, and otherwise
    /// begins in the Worktree it prepared, holding the Repository's checkout
    /// lease through to the first Turn. A Session newly made has its first
    /// Turn scheduled, and only then its Title derived.
    ///
    /// Only the user begins a Session: no Peer's Sidekick is let name itself
    /// the author of a beginning (ADR 0094), so every Session begun here is
    /// the user's and confirms the Landing's Agent Selection.
    ///
    /// `peer` is the fingerprint of the Peer the user begins it through, where
    /// they do, which begins nothing past its Posture Ceiling (ADR-0107): the
    /// posture or Mode it asks for past that is refused, and the Landing's
    /// Mode, and a Setting past it, are withheld where it asks for none.
    pub(crate) async fn begin_session(
        &self,
        mut request: CreateSessionRequest,
        peer: Option<&str>,
    ) -> Result<StoreOutcome<SessionSnapshot>, PromptRefusal> {
        if request
            .approval_posture
            .as_ref()
            .is_some_and(|posture| !posture.is_known())
        {
            return Err(PromptRefusal::UnknownApprovalPosture);
        }
        self.check_prompt_attachments(&request.prompt).await?;
        // A Session begun from issues or on a pull request links them as it
        // is made: what each says is read before any lock is taken, since who
        // is asked may be slow to say, so the links stand complete and its
        // first Turn carries them. All are read at once, so it waits on the
        // slowest alone, and not at all past an issue it is refused for.
        if request.linked_issues.len() > crate::sessions::MOST_LINKS {
            return Err(PromptRefusal::IssueLink(IssueLinkError::TooMany));
        }
        let (issue_context, pull_request) = tokio::try_join!(
            async {
                self.read_linked_issues(&mut request.linked_issues)
                    .await
                    .map_err(PromptRefusal::IssueLink)
            },
            async {
                Ok(self
                    .read_checked_out_pull_request(&mut request.linked_pull_requests)
                    .await)
            },
        )?;

        let _preparation_serial = if request.preparation_id.is_some() {
            Some(self.preparations.serial.lock().await)
        } else {
            None
        };
        let _prepared_owner_in_use = if request.preparation_id.is_some() {
            Some(self.hydrate_prompt_owner(request.prompt.id).await?)
        } else {
            None
        };
        let mut missing_preparation = false;
        let mut preparation = match request.preparation_id {
            Some(id) => match self.preparations.load(id) {
                Ok(Some(plan)) => Some(plan),
                Ok(None) => {
                    missing_preparation = true;
                    None
                }
                Err(e) => return Err(invalid_workspace(e)),
            },
            None => None,
        };
        if let Some(plan) = &mut preparation {
            if request.execution_directory != plan.destination {
                return Err(invalid_workspace(
                    "Preparation identity belongs to another execution location",
                ));
            }
            if let Some(snapshot) = self
                .rejoin_preparation(plan)
                .await
                .map_err(invalid_workspace)?
            {
                return Ok(StoreOutcome::Existing(snapshot));
            }
        }
        let mut mutation = if let Some(plan) = &preparation {
            Some(
                self.source_control
                    .mutation_guard(&plan.repository.id)
                    .await,
            )
        } else {
            None
        };
        if let Some(plan) = &preparation {
            if !plan.ready || request.execution_directory != plan.destination {
                return Err(invalid_workspace(
                    "Prepare the intended Worktree before admitting this Prompt",
                ));
            }
            SourceControlService::trusting(true, self.source_control.prepare_checkout(plan))
                .await
                .map_err(invalid_workspace)?;
        }

        let _owner_in_use = self.hydrate_prompt_owner(request.prompt.id).await?;

        if let Some(selection) = request.agent_selection.take() {
            request.agent_selection = Some(
                self.normalize_agent_selection(selection)
                    .map_err(PromptRefusal::AgentSelection)?,
            );
        } else if let Some(landing) = self.landing_selection() {
            request.agent_selection = Some(match peer.map(|peer| self.sessions.ceiling_of(peer)) {
                Some(ceiling) if !ceiling.is_unrestricted() => {
                    self.model_catalog.without_mode(landing)
                }
                _ => landing,
            });
        }
        if let Some(posture) = &request.approval_posture {
            let Some(provider) = self.beginning_provider(request.agent_selection.as_ref()) else {
                return Err(PromptRefusal::ApprovalPostureProviderUnavailable);
            };
            if !posture.governs(&provider) {
                return Err(PromptRefusal::ApprovalPostureProviderConflict);
            }
        }

        let mut location = self
            .source_control
            .resolve(&request.execution_directory.path, None)
            .await;
        if location.execution_directory.is_none() {
            return Err(PromptRefusal::RepositoryMetadata);
        }
        // A Sidekick's own Session links no pull request.
        if !request.linked_pull_requests.is_empty()
            && self.sidekick_workspace.holds(&location.workspace)
        {
            return Err(PromptRefusal::SidekickWorkspace);
        }
        if mutation.is_none()
            && !missing_preparation
            && let Some(repository) = &location.workspace.repository
        {
            mutation = Some(self.source_control.mutation_guard(&repository.id).await);
            let current = self
                .source_control
                .resolve(&request.execution_directory.path, Some(&location.workspace))
                .await;
            if current.checkout.as_ref().map(|c| &c.id) != location.checkout.as_ref().map(|c| &c.id)
                || current.execution_status != crate::protocol::ExecutionDirectoryStatus::Available
            {
                return Err(invalid_workspace(
                    "Execution location changed before admission; choose or restore the Worktree and retry",
                ));
            }
            location = current;
        }
        if location.execution_directory.is_none() {
            return Err(PromptRefusal::RepositoryMetadata);
        }
        self.sessions
            .refresh_repository_labels(&self.source_control)
            .map_err(|error| PromptRefusal::RepositoryLabels(error.to_string()))?;
        let provider = self.skill_catalog_provider(request.agent_selection.as_ref());
        if request.preparation_id.is_some()
            && !request.prompt.skill_invocations.is_empty()
            && let Some(provider) = provider.clone()
        {
            request.prompt = self
                .skill_catalog
                .rebind_prepared_prompt(
                    provider,
                    &request.execution_directory.path,
                    &request.prompt,
                )
                .await
                .map_err(|error| {
                    PromptRefusal::Skill(SkillCatalogError::InvalidInvocation(format!(
                        "Destination Skills must match before Prompt admission: {error:?}"
                    )))
                })?;
        }
        self.validate_new_prompt_skills(
            provider,
            &request.execution_directory.path,
            &request.prompt,
            SkillPromptDelivery::Initial,
        )
        .await?;

        if missing_preparation {
            return match self.sessions.existing_prepared_creation(&request) {
                Ok(Some(snapshot)) => Ok(StoreOutcome::Existing(snapshot)),
                Ok(None) => Err(invalid_workspace(
                    "Worktree preparation is unknown; prepare it before admission",
                )),
                Err(CreateSessionError::PromptConflict) => Err(PromptRefusal::PromptConflict),
                Err(_) => unreachable!("existing creation only reports Prompt conflicts"),
            };
        }

        // Checked again after every await above: the first check refuses a bad
        // binding before any checkout work and reads only, while this one also
        // stamps every bound Attachment as referenced now, which keeps a Session's
        // deletion from reclaiming it before the flush joins it (ADR 0037).
        let described = self.reference_prompt_attachments(&request.prompt).await?;

        // A Session begun in a prepared Worktree takes the identity its
        // preparation intends, and one chosen for it must be that one.
        let intended = match (&preparation, request.session_id) {
            (Some(plan), Some(chosen)) if chosen != plan.intended_session => {
                return Err(invalid_workspace(
                    "The Session's identity is not the one its Worktree preparation intends",
                ));
            }
            (Some(plan), _) => Some(plan.intended_session),
            (None, chosen) => chosen,
        };
        if !request.linked_issues.is_empty() && self.sidekick_workspace.holds(&location.workspace) {
            return Err(PromptRefusal::IssueLink(IssueLinkError::Sidekick));
        }
        let title_pending = self.derivation.will_derive(
            request
                .agent_selection
                .as_ref()
                .map(|selection| &selection.provider),
        );
        let beginning = peer.map(|peer| PeerBeginning {
            selection: PeerSelection {
                peer,
                names_mode: request
                    .agent_selection
                    .as_ref()
                    .is_some_and(|selection| self.names_mode(selection)),
            },
            provider: self.beginning_provider(request.agent_selection.as_ref()),
        });
        let admission = self.sessions.create_in(
            request,
            location,
            described,
            intended,
            None,
            title_pending,
            beginning,
        );
        let mut snapshot = match admission {
            Ok(StoreOutcome::Created(snapshot)) => snapshot,
            Ok(StoreOutcome::Existing(snapshot)) => return Ok(StoreOutcome::Existing(snapshot)),
            Err(CreateSessionError::EmptyPrompt) => return Err(PromptRefusal::EmptyPrompt),
            Err(CreateSessionError::InvalidWorkspace) => {
                return Err(invalid_workspace(
                    "Workspace must be an existing local directory",
                ));
            }
            Err(CreateSessionError::PromptConflict | CreateSessionError::SessionConflict) => {
                return Err(PromptRefusal::PromptConflict);
            }
            Err(CreateSessionError::PastCeiling(past)) => {
                return Err(PromptRefusal::PastCeiling(past));
            }
        };
        // Before anything stores the Session, so none is ever stored without
        // what it owes its Agent.
        if let Some(context) = issue_context {
            self.sessions
                .owe_issue_context(snapshot.session.id, context);
        }
        // Before anything stores the Session, so none is ever stored without
        // what it owes its Agent.
        if let Some(context) = pull_request {
            self.sessions
                .owe_pull_request_context(snapshot.session.id, context);
        }
        let title_guard = title_pending.then(|| {
            crate::sessions::TitleDerivationGuard::new(self.sessions.clone(), snapshot.session.id)
        });
        // Cloned out first, in the lock order `SessionStore` states.
        let settings = self.settings.borrow().settings.clone();
        self.settle_actorless_posture(
            self.sessions
                .reconcile_tree_approval_posture(snapshot.session.id, &settings),
        );
        snapshot = self
            .sessions
            .snapshot(snapshot.session.id)
            .unwrap_or(snapshot);
        if let Some(plan) = &mut preparation {
            self.sessions
                .persist_prepared_session(snapshot.session.id)
                .map_err(|error| invalid_workspace(error.to_string()))?;
            self.source_control
                .checkpoint(
                    crate::source_control::PreparationCheckpoint::SessionPersisted,
                    plan,
                )
                .await
                .map_err(invalid_workspace)?;
            plan.admitted_session = Some(snapshot.session.id);
            if let Err(e) = self.preparations.delete_after_admission(plan) {
                tracing::warn!("Admitted Worktree preparation intent could not be deleted: {e}");
            }
        }

        if let Some(guard) = mutation.take() {
            self.providers
                .hold_checkout_guard(snapshot.session.id, snapshot.prompts[0].id, guard);
        }
        self.providers
            .open_session(snapshot.session.id, snapshot.prompts[0].id);
        if let Some(plan) = &preparation {
            self.source_control
                .checkpoint(crate::source_control::PreparationCheckpoint::Admitted, plan)
                .await
                .map_err(invalid_workspace)?;
        }
        // After the Turn is scheduled and never in front of it: a Title is
        // cosmetic and the user's actual work does not wait on one. Only a
        // freshly created Session reaches here, which is what makes the
        // derivation once-per-Session — a retried creation answers with the
        // Session it already made and asks for nothing.
        self.derivation.derive(&snapshot, title_guard);
        Ok(StoreOutcome::Created(snapshot))
    }

    /// Creates the Worktree `preparation` plans, whose intent is already
    /// stored, under the locks its caller holds, leaving the caller to store
    /// what it made of that, and whatever it asks of the Worktree next.
    async fn create_planned_checkout(
        &self,
        preparation: &mut crate::protocol::PreparedCheckout,
    ) -> Result<crate::protocol::ResolvedWorkspace, String> {
        self.source_control
            .checkpoint(
                crate::source_control::PreparationCheckpoint::IntentPersisted,
                preparation,
            )
            .await?;
        let resolved = self.source_control.prepare_checkout(preparation).await?;
        preparation.checkout_created = true;
        Ok(resolved)
    }

    /// Prepares a new Managed Worktree for a Session about to begin from
    /// `request.source`, answering the preparation and where the Session
    /// would work, or why the Worktree is not ready yet — a failure after the
    /// preparation was recorded retains what it made, so the same preparation
    /// asked again resumes it. A preparation whose Session was already begun
    /// answers as that beginning left it.
    ///
    /// A preparation not yet recorded is named by an Errand reading its
    /// Prompt, waited on as part of making the Worktree and ahead of the
    /// locks preparation takes, so no other preparation waits with it; where
    /// that Errand names nothing, the Prompt's own words name the Worktree.
    pub(crate) async fn prepare_worktree(
        &self,
        request: PrepareCheckoutRequest,
    ) -> Result<PrepareCheckoutResult, PreparationRefusal> {
        if request.prompt.text.trim().is_empty() {
            return Err(PreparationRefusal::Invalid(
                "Prompt must contain non-whitespace text".to_owned(),
            ));
        }
        // A dropped preparation leaves no answer and no final record; the guard logs that so a
        // preparation that stalls silently can be traced to its caller going away early.
        let mut progress = PreparationProgress::begin(request.id);
        let derived_name = self.derive_worktree_name(&request, &mut progress).await;
        // Stable ID allocation and persistence precede Git mutation. The repository
        // guard is also used by admission, and can cover recovery/removal operations.
        let _serial = self.preparations.serial.lock().await;
        let mut planned_guard = None;
        let mut preparation = match self.preparations.load(request.id) {
            Ok(Some(plan)) => {
                progress.stage("resuming retained preparation");
                plan
            }
            Ok(None) => match self
                .source_control
                .plan_checkout(
                    &request,
                    derived_name.as_deref(),
                    &self.preparations.intended_destinations(),
                )
                .await
            {
                Ok((plan, guard)) => {
                    planned_guard = Some(guard);
                    if let Err(e) = self.preparations.save(&plan) {
                        return Err(progress.reject(e));
                    }
                    progress.stage("planned");
                    plan
                }
                Err(e) => return Err(progress.reject(e)),
            },
            Err(e) => return Err(progress.reject(e)),
        };
        tracing::info!(
            preparation = %preparation.id.0,
            provider = %request.provider,
            source = %preparation.source.path.display(),
            destination = %preparation.destination.path.display(),
            checkout_created = preparation.checkout_created,
            "Worktree preparation started"
        );
        let source = crate::paths::canonical(&request.source.path)
            .unwrap_or_else(|_| request.source.path.clone());
        if source != preparation.source.path && source != preparation.destination.path {
            return Err(
                progress.reject("Preparation identity belongs to another execution location")
            );
        }
        match self.rejoin_preparation(&mut preparation).await {
            Ok(Some(_)) => {
                progress.finish(&preparation, None);
                return Ok(PrepareCheckoutResult {
                    preparation,
                    location: None,
                    error: None,
                });
            }
            Ok(None) => {}
            Err(error) => {
                progress.finish(&preparation, Some(&error));
                return Ok(PrepareCheckoutResult {
                    preparation,
                    location: None,
                    error: Some(error),
                });
            }
        }
        let _mutation = match planned_guard {
            Some(guard) => guard,
            None => {
                self.source_control
                    .mutation_guard(&preparation.repository.id)
                    .await
            }
        };
        progress.stage("repository mutation guard acquired");
        let mut location = None;
        let operation = async {
            let creating = self.create_planned_checkout(&mut preparation);
            location = Some(SourceControlService::trusting(true, creating).await?);
            self.preparations.save(&preparation)?;
            progress.stage("checkout created");
            progress.stage("checkout ready; refreshing destination Skills");
            let catalog = tokio::time::timeout(
                self.checkout_skill_timeout,
                self.skill_catalog.refresh_current(SkillCatalogRequest {
                    provider: request.provider,
                    execution_directory: preparation.destination.clone(),
                }),
            )
            .await
            .map_err(|_| {
                "Destination Skill discovery timed out; Worktree retained for retry".to_owned()
            })?
            .map_err(|e| {
                format!("Destination Skills could not refresh; Worktree retained for retry: {e:?}")
            })?;
            match catalog.status {
                SkillCatalogStatus::Fresh { .. } => Ok(()),
                SkillCatalogStatus::Unavailable { message }
                | SkillCatalogStatus::Stale { message } => Err(format!(
                    "Destination Skills could not refresh; Worktree retained for retry: {message}"
                )),
                _ => Err("Destination Skills are still loading; retry".to_owned()),
            }
        }
        .await;
        let mut error = operation.err().map(|error| {
            format!(
                "Worktree preparation at {}: {error}",
                preparation.destination.path.display()
            )
        });
        preparation.ready = error.is_none();
        if let Err(e) = self.preparations.save(&preparation) {
            error = Some(e);
        }
        progress.finish(&preparation, error.as_deref());
        Ok(PrepareCheckoutResult {
            preparation,
            location,
            error,
        })
    }

    /// The name an Errand derives for the Worktree `request` asks for, where
    /// the preparation is not yet recorded — a recorded one keeps the name it
    /// was planned with — and its source lies in a Repository a Worktree can
    /// be made of, so one that planning is about to refuse waits on no Errand. Read ahead of the
    /// preparation serial: a preparation recorded meanwhile only leaves the
    /// name unused.
    async fn derive_worktree_name(
        &self,
        request: &PrepareCheckoutRequest,
        progress: &mut PreparationProgress,
    ) -> Option<String> {
        if !matches!(self.preparations.load(request.id), Ok(None)) {
            return None;
        }
        let source = self
            .source_control
            .resolve(&request.source.path, None)
            .await;
        let repository = source.workspace.repository.as_ref()?;
        if !matches!(
            repository.capabilities.create_checkout,
            crate::protocol::SourceControlCapability::Available
        ) {
            return None;
        }
        progress.stage("deriving the Worktree's name");
        self.derivation
            .worktree_name_for_prompt(
                format!("preparation {}", request.id.0),
                request.provider.clone(),
                &request.prompt,
                &source.workspace,
                &request.source.path,
            )
            .await
    }

    /// Admits a Prompt to a Session, answering the Prompt admitted, or the one
    /// an earlier attempt at the same admission already admitted, and how it
    /// was admitted. `author` names who sent it on the user's behalf, where
    /// the user did not, and the Prompt and the Message it becomes carry it.
    /// `peer` is the fingerprint of the Peer it came through, where it came
    /// through one, which has no Session running past its Posture Ceiling
    /// work for it; nor does a Sidekick here, for a Peer it has taken words of
    /// (ADR-0107).
    ///
    /// A Prompt new to a Session working in a Worktree first takes that
    /// Worktree's checkout lease, recovering the Worktree where it has gone.
    /// One admitted to begin a Turn is scheduled with the lease held through
    /// to it, and one admitted to steer a working Turn is steered in.
    pub(crate) async fn admit_prompt(
        &self,
        session_id: SessionId,
        request: AdmitPromptRequest,
        author: Option<Author>,
        peer: Option<&str>,
    ) -> Result<StoreOutcome<AdmittedPrompt>, PromptRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| PromptRefusal::Storage)?;
        if self.refuses_author(session_id, author.as_ref()) {
            return Err(PromptRefusal::SidekickWorkspace);
        }
        self.check_prompt_attachments(&request.prompt).await?;

        let _owner_in_use = self.hydrate_prompt_owner(request.prompt.id).await?;

        // Refused before its Worktree is brought back for it, and judged
        // again as it is admitted. One admitted already is answered as it
        // was.
        if !self.sessions.knows_prompt(request.prompt.id)
            && self
                .sessions
                .session(session_id)
                .is_some_and(|session| !session.is_subagent())
        {
            self.sessions
                .refuse_work_past_ceiling(session_id, peer, author.as_ref())
                .map_err(PromptRefusal::PastCeiling)?;
        }

        // A Subagent's Session takes no Prompt, which the store is about to say;
        // being asked must not bring back a Worktree its parent Moved out of.
        let mut execution = None;
        if !self.sessions.knows_prompt(request.prompt.id)
            && let Some(snapshot) = self.sessions.snapshot(session_id)
            && !snapshot.session.is_subagent()
        {
            execution = self.prepare_prompt_checkout(&snapshot).await?;
        }

        if !request.prompt.skill_invocations.is_empty()
            && !self.sessions.knows_prompt(request.prompt.id)
        {
            let Some(snapshot) = self.sessions.snapshot(session_id) else {
                return Err(PromptRefusal::SessionNotFound);
            };
            // The client's Enter always asks to steer, but an idle Session starts
            // the Prompt as a Turn of its own; judge the delivery it will get.
            let delivery = crate::sessions::effective_delivery(&snapshot, request.delivery);
            self.validate_new_prompt_skills(
                self.skill_catalog_provider(snapshot.session.agent_selection.as_ref()),
                &snapshot.session.execution_directory.path,
                &request.prompt,
                skill_delivery(delivery),
            )
            .await?;
        }

        // Checked again after every await above: the first check refuses a bad
        // binding before any checkout work and reads only, while this one also
        // stamps every bound Attachment as referenced now, which keeps a Session's
        // deletion from reclaiming it before the flush joins it (ADR 0037).
        let described = self.reference_prompt_attachments(&request.prompt).await?;

        if let Some(lease) = &execution {
            self.refuse_steer_into_recreated_worktree(session_id, request.delivery, lease)?;
        }

        match self
            .sessions
            .admit_asked_by(session_id, request, described, author, peer)
        {
            Ok(StoreOutcome::Created(admission)) => {
                let admitted = AdmittedPrompt {
                    delivery: Some(match admission.disposition {
                        PromptAdmissionDisposition::StartImmediately => PromptAdmission::NewTurn,
                        PromptAdmissionDisposition::SteerActive
                        | PromptAdmissionDisposition::SteerNext => PromptAdmission::Steer,
                        PromptAdmissionDisposition::RemainPending => PromptAdmission::Queued,
                    }),
                    prompt: admission.prompt,
                };
                self.dispatch_admitted(
                    session_id,
                    admitted.prompt.id,
                    admission.disposition,
                    execution.as_mut(),
                );
                Ok(StoreOutcome::Created(admitted))
            }
            Ok(StoreOutcome::Existing(admission)) => Ok(StoreOutcome::Existing(AdmittedPrompt {
                prompt: admission.prompt,
                delivery: None,
            })),
            Err(AdmitPromptError::EmptyPrompt) => Err(PromptRefusal::EmptyPrompt),
            Err(AdmitPromptError::SessionNotFound) => Err(PromptRefusal::SessionNotFound),
            Err(AdmitPromptError::SubagentSession) => Err(PromptRefusal::SubagentSession),
            Err(AdmitPromptError::PromptConflict) => Err(PromptRefusal::PromptConflict),
            Err(AdmitPromptError::PastCeiling(past)) => Err(PromptRefusal::PastCeiling(past)),
            Err(AdmitPromptError::Unrecorded(error)) => {
                tracing::warn!(%session_id, "a Prompt was not admitted, unrecorded: {error}");
                Err(PromptRefusal::Storage)
            }
        }
    }

    /// Promotes the queued Prompt `prompt_id` of `session_id` to steer ("Steer
    /// now"), carried out as the admission of a steer made at this moment,
    /// with the checks an admission makes of one. Under a working Turn that
    /// takes a steer the Prompt is bound to that Turn and its Provider asked
    /// to steer with it at once; under a Continuation, or with no Turn at
    /// all, it begins a Turn of its own, but where steers a completed Turn
    /// left wait to begin the next it joins them behind the last, to steer
    /// that Turn, unless it binds a Skill (ADR 0087); under the Turn a requested
    /// Compaction began it is refused (ADR 0041), and so it is under any
    /// working Turn of a Provider that takes no steer (ADR 0087). One that fails a check is
    /// refused under the answer its admission as a steer would have given,
    /// and stays queued. One already a steer is answered as it stands, and
    /// its Provider is asked nothing more. `peer` is the fingerprint of the
    /// Peer it is asked through, as [`Self::admit_prompt`] takes it.
    pub(crate) async fn promote_prompt(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
        peer: Option<&str>,
    ) -> Result<Prompt, PromotionRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| PromptRefusal::Storage)?;
        let steering = self.providers.steer_support(session_id);
        let (prompt, delivery, snapshot) = match self
            .sessions
            .promotion_candidate(session_id, prompt_id, steering)?
        {
            PromotionCandidate::AlreadySteering(prompt) => return Ok(prompt),
            PromotionCandidate::Queued {
                prompt,
                delivery,
                snapshot,
            } => (prompt, delivery, snapshot),
        };
        self.sessions
            .refuse_work_past_ceiling(session_id, peer, None)
            .map_err(PromptRefusal::PastCeiling)?;

        // A Subagent's Session holds no Prompt to promote, so its checkout
        // is never brought back here.
        let mut execution = self.prepare_prompt_checkout(&snapshot).await?;
        if !prompt.skill_invocations.is_empty() {
            let provider = self.skill_catalog_provider(snapshot.session.agent_selection.as_ref());
            validate_prompt_skills(
                &self.skill_catalog,
                provider,
                &snapshot.session.execution_directory.path,
                &InitialPrompt {
                    id: prompt.id,
                    text: prompt.text.clone(),
                    references: prompt.references.clone(),
                    skill_invocations: prompt.skill_invocations.clone(),
                    attachments: prompt.attachments.clone(),
                },
                skill_delivery(delivery),
            )
            .await?;
        }
        if let Some(lease) = &execution {
            self.refuse_steer_into_recreated_worktree(
                session_id,
                crate::protocol::PromptDelivery::Steer,
                lease,
            )?;
        }

        let promotion = self
            .sessions
            .promote_asked_by(session_id, prompt_id, steering, peer)
            .inspect_err(|error| {
                if let PromptMutationError::Unrecorded(error) = error {
                    tracing::warn!(%session_id, "a promotion was not recorded: {error}");
                }
            })?;
        self.dispatch_admitted(
            session_id,
            prompt_id,
            promotion.disposition,
            execution.as_mut(),
        );
        Ok(promotion.prompt)
    }

    /// Asks `session_id`'s Provider for what `disposition` says the Prompt
    /// `prompt_id`, just admitted or promoted, is owed: a Turn of its own,
    /// begun with `execution`'s checkout lease held through to it, or a
    /// steer of the working Turn.
    fn dispatch_admitted(
        &self,
        session_id: SessionId,
        prompt_id: PromptId,
        disposition: PromptAdmissionDisposition,
        execution: Option<&mut crate::source_control::ExecutionLease>,
    ) {
        match disposition {
            PromptAdmissionDisposition::StartImmediately => {
                if let Some(guard) = execution.and_then(|lease| lease.guard.take()) {
                    self.providers
                        .hold_checkout_guard(session_id, prompt_id, guard);
                }
                self.providers
                    .schedule_prompt(session_id, prompt_id)
                    .expect("stored Sessions retain their Provider actor");
            }
            PromptAdmissionDisposition::SteerActive => self
                .providers
                .schedule_steer(session_id)
                .expect("stored Sessions retain their Provider actor"),
            // Steered once the Turn it waits to steer works, by the actor.
            PromptAdmissionDisposition::SteerNext | PromptAdmissionDisposition::RemainPending => {}
        }
    }

    /// Takes the checkout lease of `snapshot`'s Worktree for a Prompt it is
    /// to be given, recovering the Worktree where it has gone, and refuses
    /// the Prompt where the Worktree cannot be had, or where a Linked one's
    /// Skills cannot be read afresh. Answers no lease for a Session working
    /// outside source control.
    async fn prepare_prompt_checkout(
        &self,
        snapshot: &SessionSnapshot,
    ) -> Result<Option<crate::source_control::ExecutionLease>, PromptRefusal> {
        if snapshot.session.checkout.is_none() {
            return Ok(None);
        }
        let lease = self
            .source_control
            .prepare_execution(&snapshot.session, None)
            .await
            .map_err(|e| {
                invalid_workspace(format!(
                    "Worktree unavailable; retry after resolving recovery: {e}"
                ))
            })?;
        if let Some(reading) = lease.reading.clone()
            && let Err(error) = self.sessions.record_execution_checkout(reading)
        {
            return Err(invalid_workspace(format!(
                "Cannot persist current checkout recovery facts: {error}"
            )));
        }
        if snapshot
            .session
            .checkout
            .as_ref()
            .is_some_and(|c| c.kind == crate::protocol::CheckoutKind::Linked)
            && let Some(provider) =
                self.skill_catalog_provider(snapshot.session.agent_selection.as_ref())
        {
            match tokio::time::timeout(
                self.checkout_skill_timeout,
                self.skill_catalog.refresh_current(SkillCatalogRequest {
                    provider,
                    execution_directory: snapshot.session.execution_directory.clone(),
                }),
            )
            .await
            {
                Ok(Ok(catalog))
                    if matches!(
                        catalog.status,
                        crate::protocol::SkillCatalogStatus::Fresh { .. }
                    ) => {}
                _ => {
                    return Err(invalid_workspace(
                        "Destination Skills are unavailable; Worktree retained, retry after restoring the catalog",
                    ));
                }
            }
        }
        Ok(Some(lease))
    }

    /// Refuses a Prompt asked to be delivered as `requested` that would
    /// steer the working Agent of `session_id` in a Worktree recreated under
    /// it since its Provider connected, which `lease` says.
    ///
    /// Recovery and catalog refresh await external work, so this reads the
    /// current Turn state, and the actor repeats the check at native steering.
    fn refuse_steer_into_recreated_worktree(
        &self,
        session_id: SessionId,
        requested: crate::protocol::PromptDelivery,
        lease: &crate::source_control::ExecutionLease,
    ) -> Result<(), PromptRefusal> {
        if let Some(current) = self.sessions.snapshot(session_id)
            && crate::sessions::effective_delivery(&current, requested)
                == crate::protocol::PromptDelivery::Steer
            && current.session.working_since.is_some()
            && self
                .providers
                .connected_incarnation(session_id)
                .is_some_and(|incarnation| incarnation != lease.incarnation)
        {
            return Err(invalid_workspace(
                "The Worktree was recreated while this Agent is still Working; wait for it to settle before retrying",
            ));
        }
        Ok(())
    }

    /// Interrupts a Session for `author`, answering whether it stopped work or
    /// withdrew a Prompt not yet delivered (ADR 0024).
    pub(crate) async fn interrupt_session(
        &self,
        session_id: SessionId,
        author: Option<&Author>,
    ) -> Result<InterruptOutcome, InterruptRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| InterruptRefusal::Storage)?;
        if self.refuses_author(session_id, author) {
            return Err(InterruptRefusal::SidekickWorkspace);
        }
        // A Sidekick stopping Watches its own work left running is owed no
        // Report that they ended.
        let sidekick = author.and_then(Author::sidekick_session);
        if let Some(sidekick) = sidekick {
            self.sessions.sidekick_stops_watches(sidekick, session_id);
        }
        let interrupted = self.providers.interrupt_session(session_id).await;
        // What works on Remotes beneath it stops with it, there (ADR-0095).
        let stopped_remotes = self.interrupt_remote_beneath(session_id);
        let interrupted = match interrupted {
            Err(InterruptSessionError::NothingToInterrupt) if stopped_remotes => {
                Ok(SessionInterruption::StoppedWork)
            }
            interrupted => interrupted,
        };
        // Withdrawing a Prompt, or the steers a completed Turn left waiting,
        // stops no Watch, though the second answers as stopping work does.
        if let Some(sidekick) = sidekick
            && !matches!(interrupted, Ok(SessionInterruption::StoppedWork))
        {
            self.sessions
                .sidekick_stopped_no_watches(sidekick, session_id);
        }
        interrupted
            .map(SessionInterruption::outcome)
            .map_err(|error| match error {
                InterruptSessionError::SessionNotFound => InterruptRefusal::SessionNotFound,
                InterruptSessionError::NothingToInterrupt => InterruptRefusal::NothingToInterrupt,
                InterruptSessionError::SubagentStopUnsupported => {
                    InterruptRefusal::SubagentStopUnsupported
                }
                InterruptSessionError::ProviderFailure(reason) => {
                    InterruptRefusal::ProviderFailure(reason)
                }
                InterruptSessionError::Storage(error) => {
                    tracing::warn!("an interrupt could not withdraw its Prompt: {error}");
                    InterruptRefusal::Storage
                }
            })
    }

    /// Sets a Session aside as done for now, or brings it back, for `author`,
    /// answering the summary the change left standing. A Subagent's Session
    /// — a native or brokered Subagent's here, or one a Peer owns — is
    /// neither, whoever asks: it stands with the Session it works beneath.
    pub(crate) async fn settle_session(
        &self,
        session_id: SessionId,
        settled: bool,
        author: Option<&Author>,
    ) -> Result<SessionSummary, SettleRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| SettleRefusal::Storage)?;
        if self.refuses_author(session_id, author) {
            return Err(SettleRefusal::SidekickWorkspace);
        }
        if self
            .sessions
            .session(session_id)
            .is_some_and(|session| session.is_subagent())
        {
            return Err(SettleRefusal::SubagentSession);
        }
        self.sessions
            .settle(session_id, settled)
            .map_err(|SettleSessionError::SessionNotFound| SettleRefusal::SessionNotFound)
    }

    /// Renames a Session to a Title the user wrote, answering the summary the
    /// change left standing.
    pub(crate) async fn rename_session(
        &self,
        session_id: SessionId,
        title: &str,
    ) -> Result<SessionSummary, SetTitleError> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| SetTitleError::Storage)?;
        self.sessions.set_title(session_id, title)
    }

    /// Whether a Title proposal would be derived for a Session if asked.
    pub(crate) async fn title_proposal_offered(
        &self,
        session_id: SessionId,
    ) -> Result<bool, ProposalRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| ProposalRefusal::Storage)?;
        let session = self
            .sessions
            .session(session_id)
            .ok_or(ProposalRefusal::SessionNotFound)?;
        let provider = session.agent_selection.map(|selection| selection.provider);
        Ok(self.derivation.offers_proposal(session_id, provider))
    }

    /// Derives a Title proposal from a Session's Prompts so far, storing
    /// nothing.
    pub(crate) async fn propose_title(
        &self,
        session_id: SessionId,
    ) -> Result<String, ProposalRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| ProposalRefusal::Storage)?;
        let snapshot = self
            .sessions
            .snapshot(session_id)
            .ok_or(ProposalRefusal::SessionNotFound)?;
        self.derivation.propose(&snapshot).await
    }

    /// Answers a Session's Questionnaire — or declines it — for `author`,
    /// once its Provider has taken the submission. `author` names who
    /// answers on the user's behalf, where the user does not, and the
    /// Questionnaire carries it beside its Answer.
    ///
    /// A Questionnaire is answered only while it waits on an Answer, and only
    /// with one it accepts: one Answer for each Question, each one its
    /// Question takes. The first submission accepted wins, so one that loses
    /// to another is refused as the winner left the Questionnaire standing.
    ///
    /// `peer` is the fingerprint of the Peer it is answered through, where it
    /// is, whose words the Session has taken from then on (ADR-0107).
    pub(crate) async fn answer_questionnaire(
        &self,
        session_id: SessionId,
        id: QuestionnaireId,
        submission: QuestionnaireSubmission,
        author: Option<Author>,
        peer: Option<&str>,
    ) -> Result<(), AnswerRefusal> {
        let _in_use = self
            .hydrate(session_id)
            .await
            .map_err(|_| AnswerRefusal::Storage)?;
        if self.refuses_author(session_id, author.as_ref()) {
            return Err(AnswerRefusal::SidekickWorkspace);
        }
        let Some(snapshot) = self.sessions.snapshot(session_id) else {
            return Err(AnswerRefusal::SessionNotFound);
        };
        let questionnaire = match standing_questionnaire(&snapshot, id) {
            None => return Err(AnswerRefusal::QuestionnaireNotFound),
            Some((_, outcome)) if !outcome.is_answerable() => {
                return Err(AnswerRefusal::Closed(outcome));
            }
            Some((questionnaire, _)) => questionnaire,
        };
        if let QuestionnaireSubmission::Answer { answer } = &submission {
            questionnaire
                .check(answer)
                .map_err(AnswerRefusal::Mismatch)?;
            // Before its Agent can act on it, and whether or not it lands.
            if let Some(peer) = peer {
                self.sessions.note_heard(session_id, peer);
            }
        }
        let Err(reason) = self
            .providers
            .submit_questionnaire(session_id, id, submission, author)
            .await
        else {
            return Ok(());
        };
        // As a Client reconciles a failed submission, the Questionnaire's
        // history says what became of it: refused by its Provider and open
        // again, or answered, withdrawn or ended meanwhile.
        Err(
            match self
                .sessions
                .snapshot(session_id)
                .and_then(|snapshot| standing_questionnaire(&snapshot, id).map(|(_, stood)| stood))
            {
                Some(QuestionnaireOutcome::SubmissionRejected) => AnswerRefusal::NotDelivered,
                Some(outcome) if !outcome.is_answerable() => AnswerRefusal::Closed(outcome),
                _ => AnswerRefusal::SubmissionFailed(reason),
            },
        )
    }

    /// An Agent Selection as this Server runs it, refused where it names a
    /// Provider this Server does not host or a Model its Provider does not
    /// offer.
    pub(super) fn normalize_agent_selection(
        &self,
        selection: AgentSelection,
    ) -> Result<AgentSelection, AgentSelectionRefusal> {
        if !self.hosts(&selection.provider) {
            return Err(AgentSelectionRefusal::ProviderNotHosted);
        }
        self.model_catalog
            .normalize_selection(&selection)
            .map_err(AgentSelectionRefusal::Invalid)
    }

    /// Whether `selection` chooses a Mode, which some ACP Providers relax
    /// what they ask permission for by (ADR-0093); so judged too of what
    /// cannot be told from one (see [`ModelCatalogService::without_mode`]).
    pub(super) fn names_mode(&self, selection: &AgentSelection) -> bool {
        self.model_catalog.without_mode(selection.clone()) != *selection
    }

    /// A posture owed to a Provider actor that does not exist is applied by
    /// nobody, so it is recorded as applied at once: the actor that starts next
    /// starts under it, and no reader waits on a delivery that will never come.
    pub(super) fn settle_actorless_posture(&self, update: Option<ApprovalPostureUpdate>) {
        if let Some(update) = update
            && !self.providers.has_session_actor(update.session_id)
        {
            self.sessions.mark_approval_posture_application(
                &update,
                crate::protocol::ApprovalPostureApplication::Applied,
            );
        }
    }

    /// An admitted initial Prompt is immutable even if a Client edits its retry.
    /// Hydrate only this preparation's intended Session, never the catalog.
    pub(super) async fn rejoin_preparation(
        &self,
        plan: &mut crate::protocol::PreparedCheckout,
    ) -> Result<Option<SessionSnapshot>, String> {
        let _in_use = self
            .sessions
            .hydrate(plan.intended_session)
            .await
            .map_err(|e| e.to_string())?;
        let Some(snapshot) = self.sessions.snapshot(plan.intended_session) else {
            return if plan.admitted_session.is_some() {
                Err("The admitted Session no longer exists".into())
            } else {
                Ok(None)
            };
        };
        if snapshot.session.execution_directory != plan.destination {
            return Err("Preparation Session has a conflicting execution location".into());
        }
        let pending = snapshot
            .turns
            .is_empty()
            .then(|| {
                snapshot
                    .prompts
                    .iter()
                    .find(|prompt| prompt.status == crate::protocol::PromptStatus::Pending)
            })
            .flatten();
        if let Some(prompt) = pending
            && !self.providers.has_session_actor(snapshot.session.id)
        {
            let guard = self
                .source_control
                .mutation_guard(&plan.repository.id)
                .await;
            SourceControlService::trusting(true, self.source_control.prepare_checkout(plan))
                .await?;
            let provider = self.skill_catalog_provider(snapshot.session.agent_selection.as_ref());
            if let Some(provider) = &provider {
                let catalog = tokio::time::timeout(
                    self.checkout_skill_timeout,
                    self.skill_catalog.refresh_current(SkillCatalogRequest {
                        provider: provider.clone(),
                        execution_directory: plan.destination.clone(),
                    }),
                )
                .await
                .map_err(|_| "Destination Skill discovery timed out; retry".to_owned())?
                .map_err(|error| format!("Destination Skills are unavailable; retry: {error:?}"))?;
                if !matches!(
                    catalog.status,
                    crate::protocol::SkillCatalogStatus::Fresh { .. }
                ) {
                    return Err(
                        "Destination Skills are unavailable; Worktree retained for retry".into(),
                    );
                }
            }
            let initial = InitialPrompt {
                id: prompt.id,
                text: prompt.text.clone(),
                references: prompt.references.clone(),
                skill_invocations: prompt.skill_invocations.clone(),
                attachments: prompt.attachments.clone(),
            };
            if !initial.skill_invocations.is_empty() {
                let provider =
                    provider.ok_or("No Provider is selected for the admitted Skill Invocation")?;
                // This Prompt is already known, but it has never started. Admission's
                // idempotency bypass must not skip destination validation here.
                self.skill_catalog.validate_prompt(provider, &plan.destination.path, &initial, SkillPromptDelivery::Initial)
                    .await.map_err(|error| format!("The admitted Prompt's destination Skills must be available before startup: {error:?}"))?;
            }
            self.sessions
                .persist_prepared_session(snapshot.session.id)
                .map_err(|e| e.to_string())?;
            self.providers
                .hold_checkout_guard(snapshot.session.id, prompt.id, guard);
            self.providers.open_session(snapshot.session.id, prompt.id);
        }
        plan.admitted_session = Some(snapshot.session.id);
        self.preparations.delete_after_admission(plan)?;
        Ok(Some(snapshot))
    }

    /// The Agent Selection a Session begun without one begins with: the one
    /// this Server's own user last chose on the Landing, whichever machine
    /// they chose it on; or the one last confirmed here, as a Peer does; or
    /// the built-in default.
    ///
    /// Either choice can name what this Server does not offer: the user's is
    /// remembered as it was made, and both can predate the Providers now
    /// hosted and turned on. One this Server does not offer gives way to the
    /// next rather than stranding a Session on it.
    ///
    /// `GET /health` says what this answers as the Agent a new Session would
    /// get, so a Client shows it before beginning one; it is this rule a
    /// Client reads, and none repeats it.
    pub(crate) fn landing_selection(&self) -> Option<AgentSelection> {
        self.landing_memory
            .current()
            .agent_selection
            .filter(|selection| self.is_selectable_provider(&selection.provider))
            .and_then(|selection| self.model_catalog.offered(selection))
            .or_else(|| {
                self.landing_agent_selection
                    .current()
                    .filter(|selection| self.is_selectable_provider(&selection.provider))
            })
            .or_else(|| self.model_catalog.default_selection())
    }

    /// Whether this Server hosts `provider`.
    fn hosts(&self, provider: &ProviderId) -> bool {
        self.registry.runtime(provider).is_some()
    }

    /// Whether a remembered Agent Selection may still be handed to a new
    /// Session: its Provider is one this server hosts, and one the user has
    /// left enabled. Availability is deliberately not asked here — a Provider
    /// the user can fix from outside Shaman keeps the selection they made, and
    /// the fresh-Landing default behind this is what passes over one that
    /// cannot work.
    fn is_selectable_provider(&self, provider: &ProviderId) -> bool {
        let settings = self.settings.borrow();
        self.registry
            .runtime(provider)
            .is_some_and(|runtime| runtime.is_enabled(&settings.settings))
    }

    /// The Provider a new Session beginning with `selection` will open on:
    /// `selection`'s own Provider, or the first enabled hosted Provider where
    /// no Selection was resolved yet (matching
    /// [`ProviderOrchestrator::resolve_runtime`]).
    fn beginning_provider(&self, selection: Option<&AgentSelection>) -> Option<ProviderId> {
        selection
            .map(|selection| selection.provider.clone())
            .or_else(|| {
                self.registry
                    .hosted()
                    .first_enabled(&self.settings.borrow().settings)
                    .map(|runtime| runtime.provider_id())
            })
    }

    /// The Provider whose Skill Catalog a Prompt's Skills are judged against:
    /// the one `selection` names, or the first this Server hosts where it
    /// names none.
    fn skill_catalog_provider(&self, selection: Option<&AgentSelection>) -> Option<ProviderId> {
        selection
            .map(|selection| selection.provider.clone())
            .or_else(|| {
                self.registry
                    .hosted()
                    .iter()
                    .next()
                    .map(|runtime| runtime.provider_id())
            })
    }

    /// Whether an act `author` performs on `session_id` is refused for its
    /// author: a Sidekick's act on a Sidekick's Session — a Session of the
    /// Sidekick Workspace, its own included, or one standing in a tree a
    /// Sidekick heads, wherever it works — whether the Sidekick acting is
    /// this Server's or a Peer's, so a Remote refuses for itself what no
    /// Sidekick may do; but for one of this Server's Sidekicks acting on a
    /// Session standing beneath its own, a Subagent of its tree, which is its
    /// own work wherever it stands (ADR 0043). A Sidekick's own Session, and
    /// another Sidekick's Subagents, stand beneath no Session of the
    /// Sidekick acting, so are refused it; a Peer's Sidekick heads no tree
    /// here but those its Peer owns, which that Peer bounds for itself. The
    /// user's own act never is refused, and nor is any act on a Session this
    /// Server does not hold, which is refused for that instead.
    fn refuses_author(&self, session_id: SessionId, author: Option<&Author>) -> bool {
        let sidekicks = || {
            self.sessions.session(session_id).is_some_and(|session| {
                self.sidekick_workspace.holds(&session.workspace)
                    || self
                        .sessions
                        .tree_head(session_id)
                        .is_some_and(|head| self.sidekick_workspace.is_sidekicks(&head))
            })
        };
        match author {
            None => false,
            Some(Author::Sidekick {
                session_id: sidekick,
                ..
            }) => sidekicks() && !self.sessions.stands_beneath(*sidekick, session_id),
            Some(Author::PeerSidekick { .. }) => sidekicks(),
            // An author of a kind this Server does not know is held to a Sidekick's bounds.
            Some(Author::Unknown) => true,
        }
    }

    /// Brings the tree of the Session an act names into memory, as the Session
    /// API's hydration boundary does for every request naming one.
    /// What it answers with keeps the tree there until the act is done.
    async fn hydrate(&self, session_id: SessionId) -> Result<InUse, StorageError> {
        self.sessions
            .hydrate(session_id)
            .await
            .inspect_err(|error| tracing::warn!("Session hydration failed: {error}"))
    }

    /// Brings the tree of the Session `prompt_id` is already of into memory,
    /// kept there for as long as what this answers with is held.
    async fn hydrate_prompt_owner(&self, prompt_id: PromptId) -> Result<OwnerInUse, PromptRefusal> {
        self.sessions
            .hydrate_prompt_owner(prompt_id)
            .await
            .map_err(|error| {
                tracing::warn!("Prompt owner hydration failed: {error}");
                PromptRefusal::Storage
            })
    }

    /// Refuses a Prompt whose Attachment bindings cannot stand: too many of
    /// them, a label its text does not carry where it is bound, or an
    /// Attachment this Server has not stored. Reads only, so it may run before
    /// any other work.
    async fn check_prompt_attachments(&self, prompt: &InitialPrompt) -> Result<(), PromptRefusal> {
        self.attachments
            .check_prompt(&prompt.text, &prompt.attachments)
            .await
            .map_err(attachment_refusal)
    }

    /// Refuses a Prompt as [`Self::check_prompt_attachments`] does, and
    /// otherwise stamps every Attachment it binds as referenced now, answering
    /// the descriptors the Session records beside the Prompt. Runs right before
    /// the Prompt is recorded, after every await of its admission, so no
    /// Session's deletion can reclaim a bound Attachment before the flush that
    /// joins it.
    async fn reference_prompt_attachments(
        &self,
        prompt: &InitialPrompt,
    ) -> Result<Vec<AttachmentDescriptor>, PromptRefusal> {
        self.attachments
            .reference_prompt(&prompt.text, &prompt.attachments)
            .await
            .map_err(attachment_refusal)
    }

    async fn validate_new_prompt_skills(
        &self,
        provider: Option<ProviderId>,
        execution_directory: &Path,
        prompt: &InitialPrompt,
        delivery: SkillPromptDelivery,
    ) -> Result<(), PromptRefusal> {
        if prompt.skill_invocations.is_empty() || self.sessions.knows_prompt(prompt.id) {
            return Ok(());
        }
        validate_prompt_skills(
            &self.skill_catalog,
            provider,
            execution_directory,
            prompt,
            delivery,
        )
        .await
    }
}

/// Refuses `prompt` where a Skill it invokes cannot be invoked by `provider`
/// in `execution_directory` when delivered as `delivery`.
async fn validate_prompt_skills(
    skill_catalog: &SkillCatalogService,
    provider: Option<ProviderId>,
    execution_directory: &Path,
    prompt: &InitialPrompt,
    delivery: SkillPromptDelivery,
) -> Result<(), PromptRefusal> {
    let provider = provider.ok_or_else(|| {
        PromptRefusal::Skill(SkillCatalogError::InvalidInvocation(
            "No Provider is selected for this Skill Invocation".to_owned(),
        ))
    })?;
    skill_catalog
        .validate_prompt(provider, execution_directory, prompt, delivery)
        .await
        .map_err(PromptRefusal::Skill)
}

/// How a Skill is judged for a Prompt delivered as `delivery`, which beginning
/// a Turn of its own reads as queued.
fn skill_delivery(delivery: crate::protocol::PromptDelivery) -> SkillPromptDelivery {
    match delivery {
        crate::protocol::PromptDelivery::Queue => SkillPromptDelivery::Queue,
        crate::protocol::PromptDelivery::Steer => SkillPromptDelivery::Steer,
        // Refused as the Prompt is admitted; steered were it ever not.
        crate::protocol::PromptDelivery::Unknown => SkillPromptDelivery::Steer,
    }
}

/// Why a queued Prompt was not promoted to steer: refused as the Prompt
/// stands, or under the answer its admission as a steer would have given.
#[derive(Debug)]
pub(crate) enum PromotionRefusal {
    Mutation(PromptMutationError),
    Admission(PromptRefusal),
}

impl From<PromptMutationError> for PromotionRefusal {
    fn from(error: PromptMutationError) -> Self {
        Self::Mutation(error)
    }
}

impl From<PromptRefusal> for PromotionRefusal {
    fn from(refusal: PromptRefusal) -> Self {
        Self::Admission(refusal)
    }
}

/// The Questionnaire `id` in `snapshot`, and how it stands for an Answer: as
/// its outcome says while its Turn works, and as ended once the Turn has, which
/// no Answer reaches. A request its Provider restored after a restart stands
/// after the one the restart left unavailable under the same identity, so the
/// latest is the one that speaks for it.
fn standing_questionnaire(
    snapshot: &SessionSnapshot,
    id: QuestionnaireId,
) -> Option<(Questionnaire, QuestionnaireOutcome)> {
    snapshot
        .activities
        .iter()
        .rev()
        .find_map(|activity| match activity {
            Activity::Questionnaire {
                questionnaire,
                outcome,
                turn_id,
                ..
            } if questionnaire.id == id => {
                let working = snapshot
                    .turns
                    .iter()
                    .any(|turn| turn.id == *turn_id && turn.status == TurnStatus::Active);
                Some((
                    questionnaire.clone(),
                    if outcome.is_answerable() && !working {
                        QuestionnaireOutcome::TurnEnded
                    } else {
                        *outcome
                    },
                ))
            }
            _ => None,
        })
}

fn invalid_workspace(reason: impl Into<String>) -> PromptRefusal {
    PromptRefusal::InvalidWorkspace(reason.into())
}

/// Traces one Worktree preparation from its request to its answer.
///
/// Every stage logs with the preparation's identity and elapsed time. A preparation dropped before
/// it answers, which happens when the Client's connection ends, logs the stage it was in, because
/// that outcome otherwise leaves neither an answer nor a final record behind.
struct PreparationProgress {
    id: crate::protocol::PreparationId,
    started: std::time::Instant,
    stage: &'static str,
    finished: bool,
}

impl PreparationProgress {
    fn begin(id: crate::protocol::PreparationId) -> Self {
        Self {
            id,
            started: std::time::Instant::now(),
            stage: "received",
            finished: false,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn stage(&mut self, stage: &'static str) {
        self.stage = stage;
        tracing::info!(
            preparation = %self.id.0,
            elapsed_ms = self.elapsed_ms(),
            "Worktree preparation: {stage}"
        );
    }

    /// Ends tracing for a request refused before it reached a preparation
    /// record, answering the refusal it was refused with.
    fn reject(mut self, reason: impl Into<String>) -> PreparationRefusal {
        self.finished = true;
        tracing::info!(
            preparation = %self.id.0,
            elapsed_ms = self.elapsed_ms(),
            "Worktree preparation rejected"
        );
        PreparationRefusal::Invalid(reason.into())
    }

    fn finish(&mut self, preparation: &crate::protocol::PreparedCheckout, error: Option<&str>) {
        self.finished = true;
        match error {
            None => tracing::info!(
                preparation = %self.id.0,
                elapsed_ms = self.elapsed_ms(),
                ready = preparation.ready,
                admitted = preparation.admitted_session.is_some(),
                "Worktree preparation responded"
            ),
            Some(error) => tracing::warn!(
                preparation = %self.id.0,
                elapsed_ms = self.elapsed_ms(),
                checkout_created = preparation.checkout_created,
                "Worktree preparation responded with an error: {error}"
            ),
        }
    }
}

impl Drop for PreparationProgress {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        tracing::warn!(
            preparation = %self.id.0,
            elapsed_ms = self.elapsed_ms(),
            stage = self.stage,
            "Worktree preparation ended before answering; its caller likely went away"
        );
    }
}

fn attachment_refusal(error: PromptAttachmentError) -> PromptRefusal {
    match error {
        PromptAttachmentError::Refused(refusal) => PromptRefusal::Attachment(refusal),
        PromptAttachmentError::Storage(error) => {
            tracing::warn!("Prompt Attachments could not be checked: {error}");
            PromptRefusal::Storage
        }
    }
}
