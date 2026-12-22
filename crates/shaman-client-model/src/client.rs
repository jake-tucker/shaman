//! The model one Client holds of the Servers it reads: which Server its
//! Landing stands on, how each it reads stands, the Session the main view has
//! open as it lands, and the Sessions it has heard are gone. It takes a
//! Server's answers and gives readings back; a Client draws from those in its
//! own way, and does what a transition asks of a Server itself.

use crate::access::AccessFlow;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use shaman_protocol::{
    ApprovalPosture, ApprovalPostureApplication, EffectiveSettings, ModelDescriptor, Origin,
    ProviderId, RemoteStatus, SessionChange, SessionId, SessionReference, SettingsDiagnostic,
    SettingsSnapshot, TurnStatus, UpdateApprovalPostureRequest, Workspace,
};

use crate::{
    agent_selection::AgentSelections,
    announcements::OpenSessionAnnouncements,
    approval::{ApprovalPanel, INTERVENTION_ARMING_DELAY, InterventionId},
    checkouts_and_paths::CheckoutsAndPaths,
    connection::{Connection, Lifecycle},
    destination::DestinationPurpose,
    directory_browser::DirectoryBrowser,
    draft::{Drafts, LeftBehind},
    events::{ManagedEvent, RecoveryStatus, SessionEvent},
    file_diffs::{DiffLayout, DiffSheet, FileDiffStore},
    keys::{ComposerMode, FocusedSurface, KeySurface, Keys},
    landing::finding::Way,
    landing_memory::RememberedLanding,
    listing::SessionListRequest,
    model_picker::{
        AGENT_UNAVAILABLE, ComposerAgentReading, ModelPicker, PostureCycle, PostureStatus,
        UNKNOWN_POSTURE_UPDATE_NOTICE, posture_plain_words,
    },
    moves::MovesInFlight,
    notice::ModelNotices,
    notifications::{NotificationChange, Notifications},
    palette::CommandPalette,
    questionnaire::QuestionnairePanel,
    remote_access::{KnownAccess, RemoteAccess},
    remotes::{
        KnownRemotes, LandingSentHome, OpenSessionRenamed, RemoteLeftReason, RemoteRenames,
        removed_from_this_machine,
    },
    session::{OpenSession, SessionEventTaken, UpdateRefused},
    sidebar::SidebarListing,
    subagent_picker::{AsideFocusState, SubagentPicker},
    subagent_tree::SubagentTreeFollow,
    submission::Submissions,
    transcript::TranscriptPlanner,
    view::{LiveOutputs, SessionView},
    workspace_picker::WorkspacePicker,
    workspaces::{LettingGo, WorkspaceResolutionSurface},
    worktree_picker::{CheckoutRemovalId, WorktreePicker},
};

mod access;
#[cfg(test)]
mod apart_tests;
mod approvals;
mod attaching;
mod availability;
#[cfg(test)]
mod capability_tests;
mod composing;
mod disclosing;
mod file_diffs;
#[path = "invite_ways.rs"]
pub mod invite_ways;
mod landing;
#[cfg(test)]
mod landing_agent_tests;
mod losing;
mod pull_request_work;
mod questionnaires;
mod remembering;
#[cfg(test)]
mod remembering_tests;
mod selecting;
mod sequences;
mod server;
mod subagents;
mod submitting;
#[cfg(test)]
mod tests;
mod transcribing;
mod working;

pub use access::operates_sessions;
pub use attaching::{images_held, images_refused};
pub use availability::{AvailabilityContext, CANNOT_MOVE, CommandAvailability, PaneVisibility};
pub use pull_request_work::{GitPill, LinksPill, RowBadge, RowPullRequest};
pub use selecting::AgentInView;
pub(crate) use submitting::still_resolving;
pub use working::SubagentInterventionCounts;

/// The Remote in view, the open Session's or else the Landing's, while the
/// reader is shown its loss.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnreachableRemote<'a> {
    /// The Remote's name.
    pub name: &'a str,
    /// The schedule its recovery is on.
    pub recovery: &'a RecoveryStatus,
}

/// What one Client holds of the Servers it reads.
#[derive(Clone, Debug)]
pub struct ClientModel {
    /// The Landing's Origin, the Server a Session begun from it lives on: the
    /// Client's own, or a Remote it is paired with.
    landing_origin: Origin,
    connection: Connection,
    open: OpenSession,
    /// The Sessions this Client has heard were deleted. A Sidekick whose
    /// Session is among them is still named where it sent a Prompt, by the
    /// Title it sent under, but nothing offers the way into a Session that is
    /// gone.
    departed: HashSet<SessionReference>,
    /// The effective value of every Setting, as the Client's own Server last
    /// pushed it. Client Settings govern presentation from here. The snapshot
    /// leads the lifecycle stream, so it is in hand before any Session view
    /// opens.
    settings: EffectiveSettings,
    /// Whether the Server has pushed its Settings yet: a first frame waits
    /// for them rather than briefly painting built-in defaults.
    settings_received: bool,
    /// The dotted keys a Config Document pins, from the same snapshot, so a
    /// reader's own choice can be told from a built-in default.
    pinned_settings: Vec<String>,
    /// The Config Document pinning each dotted key, retained whole from the
    /// latest snapshot so Clients can query pin status and document path.
    pinned_documents: BTreeMap<String, PathBuf>,
    /// The Config Document diagnostics from the latest Settings snapshot,
    /// retained whole so Clients read from one source of truth.
    settings_diagnostics: Vec<SettingsDiagnostic>,
    /// Each Session view this Client holds, the open Session's and any it has
    /// held on to since, with the reader's disclosure of its Transcript.
    views: HashMap<SessionReference, SessionView>,
    /// The plan of the open Session's Transcript, kept until the Transcript
    /// or the reader's disclosure moves, so every reading of it is planned
    /// once.
    transcript_plan: TranscriptPlanner,
    /// The listing the Sidebar draws, with the asks that keep it true.
    sidebar: SidebarListing,
    /// What the reader has written in each composer and not yet submitted.
    drafts: Drafts,
    /// What the reader asked of Sessions and has not yet heard the end of,
    /// with the Provisional Session and the composer line.
    pub(crate) submissions: Submissions,
    /// The Agent Selection the reader chose for the open Session, until its
    /// Server confirms it, and what each Server gives a Session naming none.
    selections: AgentSelections,
    /// What was chosen on the Landing, as this Client knows it.
    remembered: RememberedLanding,
    /// Which surface holds the keys and which composer mode is active.
    pub(crate) keys: Keys,
    /// When each live output the open Session shows was first sighted.
    live_outputs: LiveOutputs,
    /// The Sessions this Client has asked a Move of and not been answered
    /// about.
    moves: MovesInFlight,
    /// Which plan of the open Session's Transcript a Client's drawing of it
    /// was made from: moved whenever what is drawn is replaced whole — a
    /// Session hydrating, a claim begun, refused, retried or let go — so a
    /// cache of the drawing never trusts a revision across a replacement.
    transcript_generation: u64,
    /// The Remotes whose catalog streams this Client followed as the last
    /// event was taken, so one it stops following is known to have gone
    /// unheard from.
    remotes_followed: HashSet<Origin>,
    /// Where the Sessions of every Server the Client reads work: each
    /// Worktree's Checkout State and each Server's path facts.
    checkouts_and_paths: CheckoutsAndPaths,
    /// The loss of this machine's own Server, where one stands, and what it
    /// cut off.
    own_loss: Option<losing::OwnServerLoss>,
    /// The Remotes the Client's own Server last said it is paired with.
    remotes: KnownRemotes,
    /// The Remotes that refused their Session catalog for what this side may
    /// not do there, until it is read again or they are said to allow it.
    refused_catalogs: HashSet<Origin>,
    /// What each Remote lets this side do there, as was last settled.
    access: KnownAccess,
    /// The Peers the Client's own Server last said it has enrolled.
    peers: Vec<shaman_protocol::Peer>,
    peers_heard: bool,
    pub(crate) login_recovery: crate::relays::Recovery,
    pub identity_step: crate::identity_step::IdentityStep,
    pub(crate) access_reading: AccessFlow,
    /// How long a Session on its way open says nothing before it says it is
    /// loading.
    opening_loading_delay: Duration,
    /// Where the Landing stands, on its Origin and on each it has left.
    pub(crate) landing: crate::landing::Landing,
    /// What the Client awaits of a Server about where to work.
    pub(crate) resolutions: crate::landing::Resolutions,
    /// File Change diffs fetched for the open Session, kept for as long as
    /// the Client holds it.
    file_diffs: FileDiffStore,
    /// The Diff Sheet standing over the window, if open.
    diff_sheet: Option<DiffSheet>,
    /// The Diff Sheet's layout (unified or side by side), remembered across
    /// openings while the Client runs.
    diff_sheet_layout: DiffLayout,
    /// Client-local Approval panel state for the open Session.
    approvals: ApprovalPanel,
    /// Client-local Questionnaire panel state and staged per-Questionnaire
    /// drafts.
    questionnaires: QuestionnairePanel,
    /// Interventions dismissed by Esc per Session, kept while the Client runs
    /// and pruned as each Intervention settles.
    dismissed_interventions: HashMap<SessionReference, HashSet<InterventionId>>,
    /// How long a self-presented Intervention ignores keys and taps.
    intervention_arming_delay: Duration,
    /// When a self-presented Intervention starts taking input, or `None` once
    /// armed or when explicitly asked for.
    intervention_armed_until: Option<Instant>,
    /// The Workspace Picker's state, shared between the TUI and the desktop
    /// app.
    pub(crate) workspace_picker: WorkspacePicker,
    /// The Worktree Selector's state, shared between the TUI and the desktop
    /// app.
    pub(crate) worktree_picker: WorktreePicker,
    /// The Directory Browser's state, shared between the TUI and the desktop
    /// app.
    pub(crate) directory_browser: DirectoryBrowser,
    /// Shared Notices raised by the model about Shaman's own behavior.
    notices: ModelNotices,
    /// How this machine's Server's updater stands, wherever the Landing stands.
    pub(crate) update: crate::update::UpdateStanding,
    pub(crate) pairing: crate::invite::PairingProgress,
    pub(crate) verification: Option<crate::invite::Verification>,
    pub discovery: crate::discovery::FoundMachines,
    pub(crate) invite_review: Option<crate::invite::Review>,
    /// Shared pure Windows WSL2 management and bootstrap flow state, wherever
    /// the Landing stands.
    pub(crate) wsl: crate::wsl::WslFlow,
    /// Settings → Integrations, and the standing of Remotes' Forge Hosts.
    pub(crate) integrations: crate::integrations::IntegrationsSettings,
    /// Boxed, with the work on pull requests: most of a Client's time nothing
    /// of either is at hand, and a Client builds and moves the rest by value.
    pub(crate) issues: Box<crate::issues::IssuesBrowser>,
    pub(crate) pull_requests: crate::pull_request_statuses::PullRequestStatuses,
    pub(crate) pull_request_work: Box<crate::pull_request_work::PullRequestWork>,
    /// Which top-level Sessions call a reader who is not looking, with the
    /// model's whole-Server Session listing(s).
    notifications: Notifications,
    /// Open-Session state and Intervention-arrival baseline for screen-reader
    /// Announcements (E16).
    pub(crate) announcements: OpenSessionAnnouncements,
    /// Whether this machine's own Server has been onboarded, as its health and
    /// lifecycle stream last reported.
    local_onboarded: Option<bool>,
    /// The last decisive reading survives temporary custody failures.
    last_identity: Option<EstablishedIdentity>,
    replacement_review: Option<[u8; 32]>,
    replacement_request: Option<u64>,
    replacement_sequence: u64,
    identity_standing: Option<shaman_protocol::IdentityStanding>,
    /// How this machine's own Server's Serving TCP listener stands, as its
    /// lifecycle stream last said.
    serving_listener: shaman_protocol::ListenerState,
    invite_udp: shaman_protocol::UdpBindStatus,
    invite_sources: shaman_protocol::InviteSources,
    issuance: invite_ways::Issuance,
    invite_choices: Option<crate::invite_ways::Choices>,
    /// The per-tree Subagent subscription followed for the open Session.
    pub(crate) subagent_tree: SubagentTreeFollow,
    /// The Subagent Picker's selection state.
    pub(crate) subagent_picker: SubagentPicker,
    /// Unified row focus across the Aside's Sections.
    pub(crate) aside_focus: AsideFocusState,
    /// The Command Palette's open state, search query, and highlight.
    pub(crate) command_palette: CommandPalette,
    /// The Model Picker's state, per-Origin catalog cache, and staged edits.
    pub(crate) model_picker: ModelPicker,
    /// The Session and request whose Approval Posture update is currently in flight.
    posture_in_flight: Option<(SessionReference, UpdateApprovalPostureRequest)>,
    /// The most recent Approval Posture update request refused by the Server
    /// for a Session, kept so `"Try again"` can resend it.
    posture_failed: Option<(SessionReference, UpdateApprovalPostureRequest)>,
}

/// How long a Session on its way open says nothing before it says it is
/// loading, as each Client says it.
pub const OPENING_LOADING_DELAY: Duration = Duration::from_millis(300);

/// The Sessions the open Session steps back to should its Remote's Pairing
/// end, nearest first, read while the Pairings reaching them stood.
#[derive(Clone, Debug, Default)]
pub(crate) struct WayBack(Vec<crate::entrance::SteppedBack>);

impl WayBack {
    /// The way back with every Session on a Remote `ended` names left out.
    fn avoiding<'a>(&self, ended: impl IntoIterator<Item = &'a str>) -> Self {
        let ended: Vec<&str> = ended.into_iter().collect();
        Self(
            self.0
                .iter()
                .filter(|back| {
                    back.to
                        .origin
                        .remote_name()
                        .is_none_or(|name| !ended.contains(&name))
                })
                .cloned()
                .collect(),
        )
    }

    /// The nearest Session to step back to.
    fn nearest(self) -> Option<crate::entrance::SteppedBack> {
        self.0.into_iter().next()
    }
}

impl ClientModel {
    /// The model of a Client whose Landing stands on its own Server, in
    /// `current_workspace`, which has heard nothing from it yet.
    pub fn new(current_workspace: impl Into<Workspace>) -> Self {
        let current_workspace = current_workspace.into();
        Self {
            landing: crate::landing::Landing::at(current_workspace.path.clone()),
            resolutions: Default::default(),
            workspace_picker: WorkspacePicker::new(current_workspace.clone()),
            worktree_picker: WorktreePicker::default(),
            directory_browser: DirectoryBrowser::default(),
            subagent_tree: SubagentTreeFollow::default(),
            subagent_picker: SubagentPicker::default(),
            aside_focus: AsideFocusState::default(),
            command_palette: CommandPalette::default(),
            model_picker: ModelPicker::default(),
            posture_in_flight: None,
            posture_failed: None,
            landing_origin: Origin::default(),
            connection: Connection::default(),
            open: OpenSession::default(),
            departed: HashSet::new(),
            settings: EffectiveSettings::default(),
            settings_received: false,
            pinned_settings: Vec::new(),
            pinned_documents: BTreeMap::new(),
            settings_diagnostics: Vec::new(),
            views: HashMap::new(),
            transcript_plan: TranscriptPlanner::default(),
            sidebar: SidebarListing::new(current_workspace.clone()),
            drafts: Drafts::default(),
            submissions: Submissions::default(),
            selections: AgentSelections::default(),
            remembered: RememberedLanding::default(),
            keys: Keys::default(),
            live_outputs: LiveOutputs::default(),
            moves: MovesInFlight::default(),
            transcript_generation: 0,
            remotes_followed: HashSet::new(),
            checkouts_and_paths: CheckoutsAndPaths::default(),
            own_loss: None,
            remotes: KnownRemotes::default(),
            refused_catalogs: HashSet::new(),
            access: KnownAccess::default(),
            peers: Vec::new(),
            peers_heard: false,
            login_recovery: Default::default(),
            identity_step: Default::default(),
            access_reading: AccessFlow::default(),
            opening_loading_delay: OPENING_LOADING_DELAY,
            file_diffs: FileDiffStore::default(),
            diff_sheet: None,
            diff_sheet_layout: DiffLayout::default(),
            approvals: ApprovalPanel::default(),
            questionnaires: QuestionnairePanel::default(),
            dismissed_interventions: HashMap::new(),
            intervention_arming_delay: INTERVENTION_ARMING_DELAY,
            intervention_armed_until: None,
            notices: ModelNotices::default(),
            update: crate::update::UpdateStanding::default(),
            pairing: Default::default(),
            verification: None,
            discovery: Default::default(),
            invite_review: None,
            wsl: crate::wsl::WslFlow::default(),
            integrations: crate::integrations::IntegrationsSettings::default(),
            issues: Box::default(),
            pull_requests: crate::pull_request_statuses::PullRequestStatuses::default(),
            pull_request_work: Box::default(),
            notifications: Notifications::new(current_workspace),
            announcements: OpenSessionAnnouncements::default(),
            local_onboarded: None,
            last_identity: None,
            replacement_review: None,
            replacement_request: None,
            replacement_sequence: 0,
            identity_standing: None,
            serving_listener: shaman_protocol::ListenerState::Off,
            invite_udp: Default::default(),
            invite_sources: Default::default(),
            issuance: Default::default(),
            invite_choices: None,
        }
    }

    /// Which non-modal surface of this Client currently holds keyboard focus.
    pub fn focused_surface(&self) -> FocusedSurface {
        self.keys.focused_surface()
    }

    /// Which surface of this Client holds the keys right now, reconciled by
    /// rank (ADR-0084): dialogs and sheets outrank the docked Subagent Picker,
    /// which outranks the focused pane or main-view foot surface.
    pub fn key_surface(&self) -> KeySurface {
        if self.command_palette.is_open() {
            return KeySurface::CommandPalette;
        }
        if self.model_picker.is_open() {
            return KeySurface::ModelPicker;
        }
        if self.worktree_picker.open && self.worktree_picker.asks_which() {
            return KeySurface::WorktreePicker;
        }
        if self.directory_browser.is_open() {
            return KeySurface::DirectoryBrowser;
        }
        if self.worktree_picker.open {
            return KeySurface::WorktreePicker;
        }
        if self.workspace_picker.is_open() {
            return KeySurface::WorkspacePicker;
        }
        if self.diff_sheet.is_some() {
            return KeySurface::DiffSheet;
        }
        if self.subagent_picker.is_open() {
            return KeySurface::SubagentPicker;
        }
        match self.keys.focused_surface() {
            FocusedSurface::Sidebar => KeySurface::Sidebar,
            FocusedSurface::Aside => KeySurface::Aside,
            FocusedSurface::Transcript => KeySurface::Transcript,
            FocusedSurface::NoticeStrip => KeySurface::NoticeStrip,
            FocusedSurface::Main => {
                if matches!(self.keys.mode(), ComposerMode::QueuedPrompts { .. }) {
                    KeySurface::QueuedPrompts
                } else if self.has_open_intervention() {
                    KeySurface::Intervention
                } else if self.subagent_bar().is_some() {
                    KeySurface::SubagentBar
                } else {
                    KeySurface::Composer
                }
            }
        }
    }

    /// The Workspace Picker's state.
    pub fn workspace_picker(&self) -> &WorkspacePicker {
        &self.workspace_picker
    }

    /// The Workspace Picker's state, to drive.
    pub fn workspace_picker_mut(&mut self) -> &mut WorkspacePicker {
        &mut self.workspace_picker
    }

    /// The Worktree Selector's state.
    pub fn worktree_picker(&self) -> &WorktreePicker {
        &self.worktree_picker
    }

    /// The Worktree Selector's state, to drive.
    pub fn worktree_picker_mut(&mut self) -> &mut WorktreePicker {
        &mut self.worktree_picker
    }

    /// Applies the Server's answer to a Worktree removal preview or removal
    /// request, marking the Landing unavailable if the removed Worktree held
    /// it.
    pub fn take_checkout_removal_result(
        &mut self,
        request_id: CheckoutRemovalId,
        result: Result<shaman_protocol::RemoveCheckoutResult, String>,
    ) -> bool {
        self.worktree_picker.take_removal_result(
            request_id,
            result,
            &mut self.landing,
            &self.landing_origin,
        )
    }

    /// The Directory Browser's state.
    pub fn directory_browser(&self) -> &DirectoryBrowser {
        &self.directory_browser
    }

    /// The Directory Browser's state, to drive.
    pub fn directory_browser_mut(&mut self) -> &mut DirectoryBrowser {
        &mut self.directory_browser
    }

    /// The Model Picker's state and per-Origin Model Catalog cache.
    pub fn model_picker(&self) -> &ModelPicker {
        &self.model_picker
    }

    /// The Model Picker's state, to drive.
    pub fn model_picker_mut(&mut self) -> &mut ModelPicker {
        &mut self.model_picker
    }

    /// The concrete `ModelDescriptor` for the current Agent Selection (or the
    /// unique default Model when none is chosen yet), from the catalog cached
    /// for the Origin the open Session lives on, else the Landing's.
    pub fn current_model_descriptor(&self) -> Option<&ModelDescriptor> {
        self.model_picker
            .current_model_descriptor_on(self.open_origin(), self.agent_selection().as_ref())
    }

    /// The one-Session Approval Posture override chosen on the Landing, or
    /// `None` when the next Session follows its Provider's Setting.
    pub fn landing_approval_posture(&self) -> Option<ApprovalPosture> {
        self.landing.approval_posture(&self.landing_origin)
    }

    /// Sets or clears the one-Session Approval Posture override on the Landing.
    pub fn set_landing_approval_posture(&mut self, posture: Option<ApprovalPosture>) {
        self.landing
            .set_approval_posture(&self.landing_origin, posture);
    }

    /// The Provider whose Approval Posture applies on the Landing: that of
    /// the Agent a Session begun there begins with, else the unique default
    /// Model's in the cached catalog. None while it is not known which.
    pub fn landing_posture_provider(&self) -> Option<ProviderId> {
        if !self.landing_agent_is_known() {
            return None;
        }
        self.landing_agent_selection()
            .map(|selection| selection.provider)
            .or_else(|| {
                self.model_picker
                    .current_model_descriptor_on(&self.landing_origin, None)
                    .map(|model| model.provider.clone())
            })
    }

    /// The Approval Posture that the Landing's Server's Setting gives for
    /// `provider`, when known: this machine's `EffectiveSettings` on Local, or
    /// the Remote's cached Model Catalog entry on a Remote.
    pub fn landing_setting_posture(&self, provider: &ProviderId) -> Option<ApprovalPosture> {
        if self.landing_origin == Origin::Local {
            ApprovalPosture::for_provider(
                provider,
                self.model_picker.kind_on(&Origin::Local, provider),
                &self.settings,
            )
        } else {
            self.model_picker
                .catalog_setting_posture(&self.landing_origin, provider)
        }
    }

    /// Clears the Approval Posture chosen on the Landing if it belongs to
    /// another Provider than a Session begun there now begins with: a change
    /// of Provider carries nothing across.
    pub(crate) fn clear_mismatched_landing_posture(&mut self) {
        if let Some(provider) = self.landing_posture_provider()
            && let Some(posture) = self.landing.approval_posture(&self.landing_origin)
            && !posture.governs(&provider)
        {
            self.landing.clear_approval_posture(&self.landing_origin);
        }
    }

    /// Decides what cycling the Approval Posture (`⌘G` / `Ctrl+G`) does as
    /// things stand on the Landing or in an open Session, or why it cannot act
    /// in one sentence. Shared by `command_availability` (Command Palette,
    /// macOS menu bar, chord refusal) and `cycle_approval_posture`.
    pub fn plan_approval_posture_cycle(&self) -> PostureCycle {
        if self.open_session_is_subagent() {
            return PostureCycle::Unavailable(
                "A subagent's approval posture cannot be changed".to_owned(),
            );
        }
        if let Some(session) = self.open.reference().cloned() {
            let Some(posture) = self
                .open
                .snapshot()
                .and_then(|snap| snap.session.approval_posture.as_ref())
            else {
                return PostureCycle::Unavailable(
                    "This session's provider does not report an approval posture".to_owned(),
                );
            };
            let next = match self.next_posture(&posture.value, self.access_on(&session.origin)) {
                Ok(next) => next,
                Err(why) => return PostureCycle::Unavailable(why),
            };
            return PostureCycle::Session {
                session,
                request: UpdateApprovalPostureRequest {
                    posture: Some(next),
                },
            };
        }
        if self.provisional().is_some() {
            return PostureCycle::Unavailable(
                "This session has not started yet, so its approval posture cannot be changed"
                    .to_owned(),
            );
        }
        let Some(provider) = self.landing_posture_provider() else {
            return PostureCycle::Unavailable(
                "No provider is selected to change its approval posture".to_owned(),
            );
        };
        let Some(current) = self
            .landing_approval_posture()
            .filter(|posture| posture.governs(&provider))
            .or_else(|| self.landing_setting_posture(&provider))
        else {
            return PostureCycle::Unavailable(
                "This provider does not report an approval posture".to_owned(),
            );
        };
        match self.next_posture(&current, self.access_on(&self.landing_origin)) {
            Ok(next) => PostureCycle::Landing(next),
            Err(why) => PostureCycle::Unavailable(why),
        }
    }

    /// The posture after `current` that `access` allows, or why there is none
    /// other.
    fn next_posture(
        &self,
        current: &ApprovalPosture,
        access: &RemoteAccess,
    ) -> Result<ApprovalPosture, String> {
        let mut next = current.cycle_primary();
        let mut refused = None;
        // The cycle leads back to `current`, or, from one this build does not
        // know, into postures that never do.
        let mut passed = vec![current.clone()];
        loop {
            if next == ApprovalPosture::Unknown || !next.is_known() {
                return Err(UNKNOWN_POSTURE_UPDATE_NOTICE.to_owned());
            }
            if passed.contains(&next) {
                break;
            }
            match access.why_posture_not_allowed(&next) {
                None => return Ok(next),
                Some(why) => refused = Some(why),
            }
            let after = next.cycle_primary();
            passed.push(std::mem::replace(&mut next, after));
        }
        // Nothing but a limit leaves a posture no other to move to.
        refused.map_or(Ok(next), Err)
    }

    /// Applies `plan_approval_posture_cycle`: pins the next Landing posture
    /// directly, reports an unavailability sentence on the composer line, or
    /// returns the Server request for an open Session.
    pub fn cycle_approval_posture(
        &mut self,
    ) -> Option<(SessionReference, UpdateApprovalPostureRequest)> {
        match self.plan_approval_posture_cycle() {
            PostureCycle::Landing(next) => {
                self.set_landing_approval_posture(Some(next));
                self.clear_composer_line();
                None
            }
            PostureCycle::Session { session, request } => Some((session, request)),
            PostureCycle::Unavailable(reason) => {
                self.say(reason);
                None
            }
        }
    }

    /// Notes that an Approval Posture update request for `session` is on its way.
    pub fn note_posture_update_started(
        &mut self,
        session: SessionReference,
        request: UpdateApprovalPostureRequest,
    ) {
        self.posture_in_flight = Some((session.clone(), request));
        if self
            .posture_failed
            .as_ref()
            .is_some_and(|(failed_session, _)| failed_session == &session)
        {
            self.posture_failed = None;
        }
    }

    /// Notes that an Approval Posture update request for `session` was accepted
    /// by the Server.
    pub fn note_posture_update_succeeded(&mut self, session: &SessionReference) {
        if self
            .posture_in_flight
            .as_ref()
            .is_some_and(|(in_flight_session, _)| in_flight_session == session)
        {
            self.posture_in_flight = None;
        }
        if self
            .posture_failed
            .as_ref()
            .is_some_and(|(failed_session, _)| failed_session == session)
        {
            self.posture_failed = None;
        }
    }

    /// Notes that an Approval Posture update request for `session` failed or
    /// was refused by the Server, preserving the in-flight request so
    /// `"Try again"` can resend it.
    pub fn note_posture_update_failed(&mut self, session: SessionReference) {
        let in_flight = self
            .posture_in_flight
            .take_if(|(in_flight_session, _)| in_flight_session == &session);
        if let Some((session, request)) = in_flight {
            self.posture_failed = Some((session, request));
        }
    }

    /// The request `"Try again"` should resend for the open Session's failed
    /// posture update, if one can be retried.
    pub fn retry_posture_request(
        &self,
    ) -> Option<(SessionReference, UpdateApprovalPostureRequest)> {
        let reference = self.open.reference()?;
        if let Some((failed_session, request)) = &self.posture_failed
            && failed_session == reference
        {
            return Some((reference.clone(), request.clone()));
        }
        let posture = self.open.snapshot()?.session.approval_posture.as_ref()?;
        if posture.application != ApprovalPostureApplication::Failed {
            return None;
        }
        if posture.pinned {
            posture.value.is_known().then(|| {
                (
                    reference.clone(),
                    UpdateApprovalPostureRequest {
                        posture: Some(posture.value.clone()),
                    },
                )
            })
        } else {
            Some((
                reference.clone(),
                UpdateApprovalPostureRequest { posture: None },
            ))
        }
    }

    /// Everything the single reading under the composer's field shows: Provider
    /// glyph, Provider/Model/Options summary, `"from the next turn"` when a
    /// change was made while a Turn works, Approval Posture in plain words (or
    /// `"Unknown posture"`), and posture application status.
    pub fn composer_agent_reading(&self) -> ComposerAgentReading {
        let in_view = self.agent_in_view();
        let selection = match &in_view {
            AgentInView::Selected(selection) => Some(selection),
            AgentInView::NotKnown | AgentInView::Unavailable => None,
        };
        let provider = selection.map(|sel| sel.provider.clone());
        let origin = self.open_origin();
        let provider_glyph = provider
            .as_ref()
            .and_then(|provider| self.model_picker.glyph_on(origin, provider));
        let selection_parts = match &in_view {
            AgentInView::Selected(selection) => self
                .model_picker
                .selection_readings_on(origin, selection, true)
                .into_iter()
                .map(|reading| reading.text)
                .collect(),
            AgentInView::NotKnown => Vec::new(),
            AgentInView::Unavailable => vec![AGENT_UNAVAILABLE.to_owned()],
        };
        if self.open.route().is_none() {
            // Provisional Session or Landing.
            let interactive = self.provisional().is_none()
                && !self.acts_on_origin_are_refused(&self.landing_origin);
            let posture = self
                .provisional()
                .and_then(|claim| claim.approval_posture())
                .map(|chosen| {
                    self.access_on(&self.landing_origin)
                        .landing_posture(&chosen)
                })
                .or_else(|| self.landing_posture());
            let posture_unknown = posture
                .as_ref()
                .is_some_and(|posture| !posture.posture.is_known());
            let posture_words = posture.map(|posture| posture.words);
            return ComposerAgentReading {
                provider,
                provider_glyph,
                selection_parts,
                from_next_turn: false,
                posture_words,
                posture_unknown,
                posture_status: None,
                interactive,
            };
        }

        let Some((reference, snapshot)) = self.open.reference().zip(self.open.snapshot()) else {
            return ComposerAgentReading {
                provider,
                provider_glyph,
                selection_parts,
                from_next_turn: false,
                posture_words: None,
                posture_unknown: false,
                posture_status: None,
                interactive: false,
            };
        };

        let from_next_turn = snapshot
            .turns
            .iter()
            .rev()
            .find(|turn| turn.status == TurnStatus::Active)
            .and_then(|turn| turn.agent.as_ref())
            .is_some_and(|agent| selection.is_some_and(|sel| &agent.selection != sel));

        let posture = snapshot.session.approval_posture.as_ref();
        let posture_unknown = posture.is_some_and(|p| !p.value.is_known());
        let posture_words = posture.map(|p| posture_plain_words(&p.value));
        let posture_status = if self
            .posture_in_flight
            .as_ref()
            .is_some_and(|(in_flight_session, _)| in_flight_session == reference)
        {
            Some(PostureStatus::Applying)
        } else if self
            .posture_failed
            .as_ref()
            .is_some_and(|(failed_session, _)| failed_session == reference)
        {
            Some(PostureStatus::Failed { can_retry: true })
        } else {
            posture.and_then(|p| match p.application {
                ApprovalPostureApplication::Applying => Some(PostureStatus::Applying),
                ApprovalPostureApplication::NextTurn => Some(PostureStatus::NextTurn),
                ApprovalPostureApplication::Failed => Some(PostureStatus::Failed {
                    can_retry: !p.pinned || p.value.is_known(),
                }),
                ApprovalPostureApplication::Applied | ApprovalPostureApplication::Unknown => None,
            })
        };

        let interactive =
            !snapshot.session.is_subagent() && !self.acts_on_origin_are_refused(&reference.origin);
        ComposerAgentReading {
            provider,
            provider_glyph,
            selection_parts,
            from_next_turn,
            posture_words,
            posture_unknown,
            posture_status,
            interactive,
        }
    }

    /// Takes what an event of `origin`'s says of Workspaces and their Icons,
    /// Descriptions, and path facts.
    pub(crate) fn take_workspace_news(&mut self, origin: &Origin, event: &ManagedEvent) {
        match event {
            ManagedEvent::ModelCatalog(catalog) => {
                self.model_picker
                    .adopt_catalog(origin.clone(), catalog.clone());
                self.clear_mismatched_landing_posture();
            }
            ManagedEvent::WorkspaceListing(listing) => {
                self.workspace_picker.hear(origin.clone(), listing.clone());
            }
            ManagedEvent::WorkspaceIconChanged(changed) => {
                self.workspace_picker.set_workspace_icon_origin(
                    origin.clone(),
                    &changed.workspace_id,
                    changed.icon.clone(),
                );
                if origin == &self.landing_origin
                    && self.landing.workspace().id == changed.workspace_id
                {
                    self.landing.workspace_mut().icon = changed.icon.clone();
                }
            }
            ManagedEvent::WorkspaceDescriptionChanged(changed) => {
                self.workspace_picker.set_workspace_description_origin(
                    origin.clone(),
                    &changed.workspace_id,
                    changed.description.clone(),
                );
                if origin == &self.landing_origin
                    && self.landing.workspace().id == changed.workspace_id
                {
                    self.landing.workspace_mut().description = changed.description.clone();
                }
            }
            ManagedEvent::Connected(health) => {
                self.selections.note_server_health(origin, health);
                self.clear_mismatched_landing_posture();
                if origin == &self.landing_origin {
                    self.workspace_picker
                        .adopt_workspace_paths(health.workspace_paths.clone());
                }
            }
            ManagedEvent::SessionCatalogReconciled(snapshot) if origin == &self.landing_origin => {
                self.workspace_picker
                    .adopt_workspace_paths(snapshot.workspace_paths.clone());
            }
            _ => {}
        }
    }

    /// Where the Sessions of every Server the Client reads work, as each
    /// last said.
    pub fn checkouts_and_paths(&self) -> &CheckoutsAndPaths {
        &self.checkouts_and_paths
    }

    /// Takes what an event of `origin`'s says of where its Sessions work.
    pub(crate) fn take_checkouts_and_paths(&mut self, origin: &Origin, event: &ManagedEvent) {
        self.checkouts_and_paths.take(origin, event);
    }

    /// Forgets where `origin`'s Sessions work, as its Pairing ends.
    pub(crate) fn forget_checkouts_and_paths(&mut self, origin: &Origin) {
        self.checkouts_and_paths.forget(origin);
        self.pull_request_work.keep_origins(|held| held != origin);
    }

    /// The Remotes the Client's own Server last said it is paired with.
    pub fn remotes(&self) -> &KnownRemotes {
        &self.remotes
    }

    /// The Peers this machine's own Server has enrolled, in the order it
    /// lists them, as it last said they stand. When each was last seen is as
    /// of then, so it is read of one that is not connected.
    pub fn peers(&self) -> &[shaman_protocol::Peer] {
        &self.peers
    }

    /// Whether this machine's own Server has reported its enrolled Peers yet.
    pub fn peers_heard(&self) -> bool {
        self.peers_heard
    }

    /// The Servers this Client reaches, by their keys, which a Session
    /// another Server names on its Remote is matched against.
    pub fn pairings(&self) -> crate::pairings::Pairings {
        self.remotes.pairings()
    }

    /// Hands the Client's own Pairings, as they stand, to everything that
    /// reaches a Session another Server names through them.
    pub(crate) fn share_pairings(&mut self) {
        let pairings = self.remotes.pairings();
        self.subagent_tree.know_pairings(pairings.clone());
        self.notifications.know_pairings(pairings);
    }

    /// Takes the fingerprint of the Client's own Server's key, as that Server
    /// gives it, so a Session another Server names on this machine is
    /// reached here.
    pub fn know_own_fingerprint(&mut self, fingerprint: impl Into<String>) {
        self.remotes.know_own_fingerprint(fingerprint.into());
        self.share_pairings();
    }

    /// Takes the Client's own Server's listing of its Remotes: settles and
    /// purges every removed Remote FIRST (as [`Self::origin_ended`] says), and
    /// THEN atomically re-keys every model state held under a renamed Remote
    /// in place, so a coalesced `remove(X) + rename(Y -> X)` never collides or
    /// overwrites live state.
    pub(crate) fn hear_remotes(
        &mut self,
        remotes: Vec<shaman_protocol::Remote>,
        now: Instant,
    ) -> crate::entrance::Applied {
        let granted = self.remotes.listed().to_vec();
        let (mut changed, way_back) = self.change_remotes(|known| known.hear(remotes));
        let mut applied = crate::entrance::Applied::default();
        let mut ended = changed.ended();
        // The Landing's goes first, so a Session ending with it is left for a
        // Landing already on this machine, whose composer line says why the
        // Session ended.
        ended.sort_by_key(|(name, _)| self.landing_origin.remote_name() != Some(name.as_str()));
        let way_back = way_back.avoiding(ended.iter().map(|(name, _)| name.as_str()));
        for (name, reason) in ended {
            let message = match reason {
                RemoteLeftReason::RemovedFromThisMachine => removed_from_this_machine(&name),
                _ => reason.notice_text(&name),
            };
            let origin = Origin::Remote(name.clone());
            self.origin_ended(&origin, reason, message, &way_back, now, &mut applied);
        }
        for name in &changed.removed {
            applied
                .notifications
                .extend(self.purge_removed_origin(&Origin::Remote(name.clone())));
        }
        for (name, status) in &changed.status_failed {
            let origin = Origin::Remote(name.clone());
            if *status == RemoteStatus::Revoked {
                applied
                    .notifications
                    .extend(self.purge_removed_origin(&origin));
            } else {
                applied
                    .notifications
                    .extend(self.purge_incompatible_origin(&origin));
            }
        }
        let renames = RemoteRenames::from_renamed(&changed.renamed);
        if !renames.is_empty() {
            let open_renamed = self
                .open
                .route()
                .is_some_and(|open| renames.renamed_origin(&open.origin).is_some());
            applied.notifications.extend(self.rename_origins(&renames));
            changed.open_renamed =
                self.open
                    .route()
                    .filter(|_| open_renamed)
                    .map(|session| OpenSessionRenamed {
                        session: session.clone(),
                        hydrated: self.open.projection().is_some(),
                    });
        }
        self.remembered.follow_remotes(self.remotes.listed());
        self.hear_grants(&granted);
        self.settle_access(now, &mut applied);
        applied.notifications.extend(
            self.notifications
                .reconcile_known_remotes(self.remotes.listed()),
        );
        applied.remotes = Some(changed);
        applied
    }

    /// Changes the Remotes as `change` does, and hands the Pairings that
    /// leaves to everything that reaches a Session through them. The way back
    /// from the open Session is read first, while the Pairings that reach
    /// its ancestors still stand.
    pub(crate) fn change_remotes<R>(
        &mut self,
        change: impl FnOnce(&mut KnownRemotes) -> R,
    ) -> (R, WayBack) {
        let way_back = self.way_back();
        let changed = change(&mut self.remotes);
        self.share_pairings();
        (changed, way_back)
    }

    /// The Sessions the open Session would step back to, nearest first: its
    /// ancestors as the followed tree reaches them, up to the top-level
    /// Session; and where no tree holds it, the parent its own Session names
    /// and the top-level Session its tree is asked through, as for a
    /// Subagent opened from its Intervention's Notification.
    fn way_back(&self) -> WayBack {
        let Some(open) = self.open.route() else {
            return WayBack::default();
        };
        if let Some(tree) = self.subagent_tree.tree_for(open) {
            let top = tree.top_level_reference();
            return WayBack(
                tree.trail_for(open)
                    .into_iter()
                    .rev()
                    .map(|crumb| crate::entrance::SteppedBack {
                        subagent: crumb.reference != top,
                        to: crumb.reference,
                    })
                    .collect(),
            );
        }
        let parent = self
            .open
            .snapshot()
            .and_then(|snapshot| snapshot.session.parent)
            .map(|parent| crate::entrance::SteppedBack {
                to: SessionReference::new(open.origin.clone(), parent),
                subagent: false,
            });
        let asked_through = self
            .subagent_tree
            .tree_request(Some(open))
            .filter(|tree| tree != open)
            .map(|tree| crate::entrance::SteppedBack {
                to: tree,
                subagent: false,
            });
        WayBack(parent.into_iter().chain(asked_through).collect())
    }

    /// The Pairing of the Remote `origin` ended, or it can no longer be
    /// spoken with, as `reason` says. What stands there leaves it, and nothing
    /// else moves:
    ///
    /// - the open Session, where it lives there, ends: the reader steps back
    ///   along `way_back` where an ancestor survives, and otherwise to the
    ///   Landing, their draft with them;
    /// - the Landing, where it stands there, goes to this machine, a Session
    ///   open on another Server staying as it is.
    ///
    /// The Notice says why, and so does the composer line, in `message`, where
    /// the reader comes to the Landing. Two may end in one listing, the
    /// Landing's and the open Session's, so `applied` gathers what each came
    /// to.
    pub(crate) fn origin_ended(
        &mut self,
        origin: &Origin,
        reason: RemoteLeftReason,
        message: String,
        way_back: &WayBack,
        now: Instant,
        applied: &mut crate::entrance::Applied,
    ) {
        let Some(name) = origin.remote_name() else {
            return;
        };
        let landing_there = self.landing_origin == *origin;
        let ended = self
            .open
            .route()
            .filter(|route| route.origin == *origin)
            .cloned();
        let mut released = None;
        for prompt_id in self.submissions_pending_to(origin) {
            let let_go = self.fail_pending_submission(prompt_id, message.clone());
            released = released.or(let_go);
        }
        if !landing_there && ended.is_none() {
            return;
        }
        self.end_recovery(origin);
        let mut left_behind = LeftBehind::default();
        let stands_elsewhere = ended.is_none() && self.open.route().is_some();
        let back = ended
            .as_ref()
            .and_then(|_| way_back.avoiding([name]).nearest());
        if let Some(reference) = &ended {
            if back.is_none() {
                left_behind = self.recover_draft_to_landing(reference);
            }
            self.drop_view(reference);
            self.subagent_picker.close();
            self.aside_focus.clear();
            self.keys.close();
        }
        if !stands_elsewhere {
            let (left, let_go) = self.leave_session();
            applied.left |= left && back.is_none();
            released = released.or(let_go);
            self.block_session_events();
        }
        if landing_there {
            let at_landing = self.stand_landing_on(Origin::Local, Way::Home);
            left_behind.in_draft.extend(at_landing.in_draft);
            left_behind.elsewhere.extend(at_landing.elsewhere);
            applied.landing_sent_home = Some(LandingSentHome {
                origin: origin.clone(),
                reason,
            });
        }
        self.note_left_behind_attachments(&left_behind.in_draft);
        applied.left_behind.in_draft.extend(left_behind.in_draft);
        applied.left_behind.elsewhere.extend(left_behind.elsewhere);
        if let Some(back) = back {
            let let_go = self.open_session(back.to.clone(), now);
            self.note_subagent_tree_opened(&back.to, None, now);
            released = released.or(let_go);
            applied.stepped_back = Some(back);
        } else if !stands_elsewhere {
            self.say(message);
        }
        applied.ended = applied.ended.take().or(ended);
        applied.released = applied.released.take().or(released);
        self.notices.receive_remote_ended(
            name,
            reason,
            self.remotes()
                .named(name)
                .map(|remote| remote.fingerprint.clone()),
        );
    }

    /// Purges every model store entry belonging to a removed or revoked Remote,
    /// returning any Notification withdrawals owed for that Remote's Sessions.
    pub(crate) fn purge_removed_origin(&mut self, origin: &Origin) -> Vec<NotificationChange> {
        self.login_recovery.retries.retain(|(o, _)| o != origin);
        self.sidebar.end_origin(origin);
        self.landing.forget(origin);
        self.forget_checkouts_and_paths(origin);
        self.end_pairing(origin);
        self.drafts.forget_origin(origin);
        self.views
            .retain(|reference, _| reference.origin != *origin);
        self.departed
            .retain(|reference| reference.origin != *origin);
        self.moves.forget_origin(origin);
        self.remotes_followed.remove(origin);
        self.file_diffs.forget_origin(origin);
        if self.approvals.forget_origin(origin) | self.questionnaires.forget_origin(origin) {
            self.intervention_armed_until = None;
        }
        self.dismissed_interventions
            .retain(|reference, _| reference.origin != *origin);
        self.workspace_picker.forget_origin(origin);
        self.model_picker.forget_origin(origin);
        if self
            .posture_in_flight
            .as_ref()
            .is_some_and(|(r, _)| r.origin == *origin)
        {
            self.posture_in_flight = None;
        }
        if self
            .posture_failed
            .as_ref()
            .is_some_and(|(r, _)| r.origin == *origin)
        {
            self.posture_failed = None;
        }
        self.forget_own_loss_origin(origin);
        self.notices.forget_origin(origin);
        self.subagent_tree.forget_origin(origin);
        self.subagent_picker.forget_origin(origin);
        self.aside_focus.forget_origin(origin);
        self.reconcile_subagent_picker();
        self.notifications.purge_origin(origin)
    }

    /// Purges live rows, cached views, overlays, and standing Notifications
    /// for a Remote that cannot currently be spoken with (`Behind` or `Ahead`)
    /// while leaving its Pairing standing in `self.remotes` so updating either
    /// side heals it.
    pub(crate) fn purge_incompatible_origin(&mut self, origin: &Origin) -> Vec<NotificationChange> {
        self.login_recovery.retries.retain(|(o, _)| o != origin);
        self.sidebar.end_origin(origin);
        self.landing.clear_approval_posture(origin);
        self.end_recovery(origin);
        self.submissions.forget_origin(origin);
        self.views
            .retain(|reference, _| reference.origin != *origin);
        self.departed
            .retain(|reference| reference.origin != *origin);
        self.moves.forget_origin(origin);
        self.remotes_followed.remove(origin);
        self.file_diffs.forget_origin(origin);
        if self.approvals.forget_origin(origin) | self.questionnaires.forget_origin(origin) {
            self.intervention_armed_until = None;
        }
        self.dismissed_interventions
            .retain(|reference, _| reference.origin != *origin);
        self.forget_own_loss_origin(origin);
        self.notices.forget_origin(origin);
        self.subagent_tree.forget_origin(origin);
        self.subagent_picker.forget_origin(origin);
        self.aside_focus.forget_origin(origin);
        self.reconcile_subagent_picker();
        self.notifications.mark_incompatible(origin)
    }

    /// Re-keys every model state held under renamed Remotes in one atomic pass,
    /// preserving the Landing, Landing memories, open Session, drafts,
    /// submissions, views, selections, moves, recovery state, Checkout States,
    /// Sidebar listing, and Notifications in place.
    fn rename_origins(&mut self, renames: &RemoteRenames) -> Vec<NotificationChange> {
        renames.apply_origin(&mut self.landing_origin);
        self.connection.rename_origins(renames);
        for (origin, _) in &mut self.login_recovery.retries {
            renames.apply_origin(origin);
        }
        self.open.rename_origins(renames);
        renames.rekey_reference_set(&mut self.departed);
        renames.rekey_reference_map(&mut self.views);
        self.sidebar.rename_origins(renames);
        self.drafts.rename_origins(renames);
        self.submissions.rename_origins(renames);
        self.selections.rename_origins(renames);
        self.moves.rename_origins(renames);
        renames.rekey_origin_set(&mut self.remotes_followed);
        renames.rekey_origin_set(&mut self.refused_catalogs);
        self.access = self.access.renamed(renames);
        self.share_access();
        self.checkouts_and_paths.rename_origins(renames);
        self.pull_request_work.rename_origins(renames);
        self.rename_own_loss_origins(renames);
        self.landing.rename_origins(renames);
        self.file_diffs.rename_origins(renames);
        self.approvals.rename_origins(renames);
        self.questionnaires.rename_origins(renames);
        renames.rekey_reference_map(&mut self.dismissed_interventions);
        self.workspace_picker.rename_origins(renames);
        self.worktree_picker.rename_origins(renames);
        self.directory_browser.rename_origins(renames);
        self.model_picker.rename_origins(renames);
        if let Some((session, _)) = &mut self.posture_in_flight {
            renames.apply_reference(session);
        }
        if let Some((session, _)) = &mut self.posture_failed {
            renames.apply_reference(session);
        }
        self.notices.rename_origins(renames);
        self.subagent_tree.rename_origins(renames);
        self.subagent_picker.rename_origins(renames);
        self.aside_focus.rename_origins(renames);
        self.announcements.rename_origins(renames);
        self.notifications.rename_origins(renames)
    }

    /// Observes the open Session after an event landed, returning any
    /// fixed-word Announcements owed by the transition.
    pub(crate) fn observe_announcements(
        &mut self,
        newly_created: bool,
    ) -> Vec<crate::announcements::Announcement> {
        let held = self.interventions_are_out_of_reach();
        self.announcements.observe(
            self.open.reference(),
            self.open.snapshot(),
            held,
            newly_created,
        )
    }

    /// The listing the Sidebar draws.
    pub fn sidebar(&self) -> &SidebarListing {
        &self.sidebar
    }

    /// The listing the Sidebar draws, for what a Client's Sidebar does to it:
    /// taking a listing, a catalog's event or the reader's choice of
    /// population, and handing over the asks it owes.
    ///
    /// It is lent whole, its own methods being the acts on it, as a
    /// [`SessionView`]'s are on a view. What a reader does to it — its scope,
    /// its search — stays its own acts until the Sidebar's own issue (#861)
    /// decides otherwise. A catalog event's share for it is taken through
    /// its own acts too, by the Client's Sidebar rather than the entrance:
    /// a Sidebar keeping its reader on a row reads where they stand between
    /// a reconciled catalog's two acts, `mark_origin_catalog_current` and
    /// then `mark_origin_answering`, so the two cannot run as one.
    pub fn sidebar_mut(&mut self) -> &mut SidebarListing {
        &mut self.sidebar
    }

    /// What the reader has written in each composer and not yet submitted.
    pub fn drafts(&self) -> &Drafts {
        &self.drafts
    }

    /// The drafts, for a Client's editor to edit through each draft's own
    /// acts, key by key: it is lent whole, as the Sidebar's listing is.
    pub fn drafts_mut(&mut self) -> &mut Drafts {
        &mut self.drafts
    }

    /// The Landing's Origin, which only a deliberate choice of where to begin,
    /// or its Pairing ending, moves. What is open may live on another:
    /// [`Self::open_origin`].
    pub fn landing_origin(&self) -> &Origin {
        &self.landing_origin
    }

    /// How the Client's own Server and every Origin it reads stand.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Shared Notices raised by the model about Shaman's own behavior.
    pub fn notices(&self) -> &ModelNotices {
        &self.notices
    }

    /// Shared Notices raised by the model, to dismiss one or withdraw one.
    pub fn notices_mut(&mut self) -> &mut ModelNotices {
        &mut self.notices
    }

    /// How this machine's Server's updater stands.
    pub fn update(&self) -> &crate::update::UpdateStanding {
        &self.update
    }

    /// How this machine's Server's updater stands, to take what the Client
    /// read of it and to note what it asked.
    pub fn update_mut(&mut self) -> &mut crate::update::UpdateStanding {
        &mut self.update
    }

    /// How Windows WSL2 discovery, bootstrap, and lifecycle stand.
    pub fn wsl(&self) -> &crate::wsl::WslFlow {
        &self.wsl
    }

    /// Mutable access to the shared WSL2 flow state machine.
    pub fn wsl_mut(&mut self) -> &mut crate::wsl::WslFlow {
        &mut self.wsl
    }

    /// How this machine's Forge Hosts stand, as Settings → Integrations
    /// manages them, and what Remotes said of theirs.
    pub fn integrations(&self) -> &crate::integrations::IntegrationsSettings {
        &self.integrations
    }

    pub fn integrations_mut(&mut self) -> &mut crate::integrations::IntegrationsSettings {
        &mut self.integrations
    }

    /// The Issues browser.
    pub fn issues(&self) -> &crate::issues::IssuesBrowser {
        &self.issues
    }

    /// The Issues browser, to act on it and take its answers.
    pub fn issues_mut(&mut self) -> &mut crate::issues::IssuesBrowser {
        &mut self.issues
    }

    /// Opens the Issues browser, reading the Remotes paired as they now are.
    pub fn arrive_at_issues(&mut self) {
        let remotes = self.paired_remotes();
        self.issues.stand_in(
            self.landing_origin.clone(),
            self.landing.workspace().clone(),
        );
        self.issues.arrive(remotes);
    }

    /// How the pull requests a surface shows stand.
    pub fn pull_requests(&self) -> &crate::pull_request_statuses::PullRequestStatuses {
        &self.pull_requests
    }

    /// How those pull requests stand, to say which are shown and take what is
    /// answered of them.
    pub fn pull_requests_mut(&mut self) -> &mut crate::pull_request_statuses::PullRequestStatuses {
        &mut self.pull_requests
    }

    /// What is to be asked of the pull requests shown, those the issues read
    /// since name among them.
    pub fn take_pull_request_asks(
        &mut self,
    ) -> Vec<crate::pull_request_statuses::PullRequestStatusesAsk> {
        for (origin, named) in self.issues.take_pull_requests_read() {
            self.pull_requests.read(&origin, named);
        }
        self.pull_requests.take_asks()
    }

    /// How the checks of `linked`, a pull request an issue `origin`'s Server
    /// read names, stand in words, where anything is known of them.
    pub fn linked_checks(
        &self,
        origin: &Origin,
        linked: &shaman_protocol::IssueLinkedPullRequest,
    ) -> Option<(&'static str, crate::status::StatusRole)> {
        let pull_request = shaman_protocol::PullRequestRef::of_page(&linked.url)?;
        let snapshot = self.pull_requests.of(origin, &pull_request)?;
        crate::pull_request_statuses::checks_words(snapshot.checks_state)
    }

    /// Has the Issues browser read the Remotes now paired, and no other.
    pub fn reconcile_issues(&mut self) {
        let remotes = self.paired_remotes();
        let paired = |origin: &Origin| {
            origin
                .remote_name()
                .is_none_or(|name| remotes.iter().any(|remote| remote == name))
        };
        self.pull_requests.keep_origins(paired);
        self.issues.set_remotes(remotes);
    }

    /// Has the Issues browser read which Sessions link an issue again where
    /// one of `origin`'s was linked to one or let go of one, or is gone.
    pub(crate) fn take_issue_links(&mut self, origin: &Origin, event: &ManagedEvent) {
        if matches!(
            event,
            ManagedEvent::SessionLinkedIssuesChanged(_) | ManagedEvent::SessionDeleted(_)
        ) {
            self.issues.links_changed(origin);
        }
    }

    fn paired_remotes(&self) -> Vec<String> {
        self.remotes
            .listed()
            .iter()
            .map(|remote| remote.name.clone())
            .collect()
    }

    /// Takes the start of a Session from an issue onto the Landing: the issue
    /// is attached to it, and where `worktree.newForIssues` says so a new
    /// Worktree is what it begins in wherever it comes to stand, until the
    /// reader says otherwise. Where it stands is the Client's to settle: in
    /// the Workspace the issue names, or one the reader picks.
    pub fn begin_from_issue(&mut self, start: &crate::issues::StartFromIssue) {
        let new_worktree = self.settings().worktree.new_for_issues;
        self.landing.attach_issue(start.link.clone(), new_worktree);
        self.intend_worktree_for_issue();
    }

    /// Takes what one of this Client's asks of the updater came to, raising
    /// a rollback's Notice where the Server gave this Client it, and answers
    /// what the Client has to show of it.
    pub fn hear_update_answer(
        &mut self,
        answer: crate::update::UpdateAnswer,
    ) -> crate::update::UpdateHeard {
        let heard = self.update.hear_answer(answer);
        if let crate::update::UpdateHeard::RolledBack(notice) = &heard {
            self.notices
                .receive_update_rolled_back(notice, &crate::update::rollback_notice_text(notice));
        }
        heard
    }

    /// The model's notification decision state and whole-Server catalog.
    pub fn notifications(&self) -> &Notifications {
        &self.notifications
    }

    /// The model's notification decision state, to configure or drain.
    pub(crate) fn notifications_mut(&mut self) -> &mut Notifications {
        &mut self.notifications
    }

    /// Sets how long outcome Notifications (`Failed` and `Finished`) are held
    /// before raising so another Client's Viewed report can land first.
    pub fn set_notification_hold_delay(&mut self, delay: Duration) {
        self.notifications.set_outcome_hold_delay(delay);
    }

    /// Asks the model to hold every paired Remote's catalog (or stops asking):
    /// the desktop app turns this on while it runs, and the TUI leaves it off.
    /// Turning it on queues initial listing requests for any already-known
    /// non-Revoked Remotes not yet loaded.
    pub fn hold_paired_remote_catalogs(&mut self, hold: bool) {
        let listed = self.remotes.listed().to_vec();
        self.notifications
            .set_hold_paired_remote_catalogs(hold, &listed);
    }

    /// Remote catalog streams the runtime should keep open for notifications:
    /// empty until [`Self::hold_paired_remote_catalogs`] is enabled, and then
    /// every paired non-Revoked Remote.
    pub fn notification_catalog_origins(&self) -> HashSet<Origin> {
        self.notifications.catalog_origins(self.remotes.listed())
    }

    /// Hands over every pending `ListSessions` ask queued for the model's
    /// whole-Server catalog (`SessionListSurface::Notifications`), once each.
    pub fn take_notification_listing_requests(&mut self) -> Vec<SessionListRequest> {
        self.notifications.take_listing_requests()
    }

    /// Earliest deadline at which a held outcome Notification is due to fire,
    /// or `None` when no outcome is held.
    pub fn next_notification_deadline(&self) -> Option<Instant> {
        self.notifications.next_deadline()
    }

    /// Withdraws every currently standing Notification and drops all held
    /// outcomes (for example, when the desktop app quits).
    pub fn withdraw_all_notifications(&mut self) -> Vec<NotificationChange> {
        self.notifications.withdraw_all()
    }

    /// Records a Notice when moving the Landing demoted Attachment labels in
    /// the current draft to plain text.
    pub(crate) fn note_left_behind_attachments(
        &mut self,
        in_draft: &[crate::text_binding::BoundAttachment],
    ) {
        if in_draft.is_empty() {
            return;
        }
        let names: Vec<String> = in_draft
            .iter()
            .map(|bound| {
                bound
                    .label()
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned()
            })
            .collect();
        self.notices.receive_left_behind_attachments(&names);
    }

    /// Whether this machine's own Server has been onboarded, or `None` before
    /// any Server has answered.
    pub fn local_onboarded(&self) -> Option<bool> {
        self.local_onboarded
    }

    /// How this machine's own Server's identity key stands, or `None` before
    /// its lifecycle stream has said.
    pub fn identity_standing(&self) -> Option<&shaman_protocol::IdentityStanding> {
        self.identity_standing.as_ref()
    }

    /// Freeze the affected set at the start of review, never at submission.
    pub fn review_identity_replacement(&mut self) {
        self.replacement_request = None;
        self.replacement_review = self.identity_standing.as_ref().and_then(|s| s.review);
    }

    pub fn begin_identity_replacement(&mut self) -> Option<(u64, [u8; 32])> {
        let review = self.reviewed_identity()?;
        if self.replacement_request.is_some() {
            return None;
        }
        self.replacement_sequence += 1;
        self.replacement_request = Some(self.replacement_sequence);
        Some((self.replacement_sequence, review))
    }

    pub fn replacement_pending(&self) -> bool {
        self.replacement_request.is_some()
    }

    pub fn finish_identity_replacement(&mut self, id: u64) -> bool {
        self.replacement_request
            .take_if(|request| *request == id)
            .is_some()
    }

    pub fn reviewed_identity(&self) -> Option<[u8; 32]> {
        self.replacement_review
            .filter(|id| Some(*id) == self.identity_standing.as_ref().and_then(|s| s.review))
    }

    /// A failed read is not evidence of replacement. Compare the next decisive
    /// reading with the last known identity, even across a run of failed reads.
    pub fn identity_changed(&self, next: &shaman_protocol::IdentityStanding) -> bool {
        use shaman_protocol::LocalIdentityRecordState as Record;
        match (&self.last_identity, &next.record) {
            (Some(_), Some(Record::Absent)) => true,
            (Some(EstablishedIdentity::Lost), Some(Record::Present { .. })) => true,
            (Some(EstablishedIdentity::Known(old)), Some(record)) => {
                record.fingerprint().is_some_and(|fp| fp != old)
            }
            _ => false,
        }
    }

    pub(crate) fn hear_identity_standing(&mut self, standing: shaman_protocol::IdentityStanding) {
        use shaman_protocol::LocalIdentityRecordState as Record;
        let changed = self.identity_changed(&standing);
        if changed {
            self.access_reading.clear_on_identity_change();
            self.issuance.stop();
            self.cancel_invite_ways();
            self.reset_login_recovery();
        }
        match &standing.record {
            Some(Record::Absent) => self.last_identity = None,
            Some(Record::Unusable {
                fingerprint: None, ..
            }) => self.last_identity = Some(EstablishedIdentity::Lost),
            Some(record) if let Some(fp) = record.fingerprint() => {
                self.last_identity = Some(EstablishedIdentity::Known(fp.into()))
            }
            _ => {}
        }
        if changed || self.replacement_review != standing.review {
            self.replacement_review = None;
            self.replacement_request = None;
        }
        self.identity_standing = Some(standing);
    }

    /// How this machine's own Server's Serving TCP listener stands, as last
    /// reported by its lifecycle stream.
    pub fn serving_listener(&self) -> &shaman_protocol::ListenerState {
        &self.serving_listener
    }

    pub(crate) fn hear_serving_listener(&mut self, state: shaman_protocol::ListenerState) {
        if let Some(c) = &mut self.invite_choices {
            c.observe_ports(&state, &self.invite_sources);
            c.listener_observed(state.reachable_by_others());
        }
        self.serving_listener = state;
    }

    /// Live direct TCP addresses last pushed by the local Server's read-only
    /// `DirectAddressMonitor`.
    pub fn serving_direct_addresses(&self) -> &[std::net::SocketAddr] {
        &self.invite_sources.addresses
    }

    pub(crate) fn hear_serving_direct_addresses(
        &mut self,
        addresses: shaman_protocol::InviteSources,
    ) {
        if let Some(c) = &mut self.invite_choices {
            c.observe_ports(&self.serving_listener, &addresses);
        }
        self.invite_sources = addresses;
    }

    /// The Session the main view has open.
    pub fn open(&self) -> &OpenSession {
        &self.open
    }

    /// The Session the main view has open, to change.
    pub(crate) fn open_mut(&mut self) -> &mut OpenSession {
        &mut self.open
    }

    /// Has what reads of the Landing's Server follow the Landing to `origin`,
    /// where it stands from now on: the Workspace Picker lists that one's, and
    /// the Model Picker reads whichever Server is in view then.
    pub(crate) fn follow_landing_to(&mut self, origin: Origin) {
        self.landing_origin = origin.clone();
        self.workspace_picker.adopt_origin(origin.clone());
        if let Some(paths) = self.checkouts_and_paths.paths_for(&origin) {
            self.workspace_picker.adopt_workspace_paths(paths);
        }
        self.workspace_picker
            .adopt_workspace(self.landing.workspace().clone());
        self.look_from_view();
    }

    /// Has the Model Picker read the catalog of the Server in view: the open
    /// Session's, or the Landing's.
    fn look_from_view(&mut self) {
        let origin = self.open_origin().clone();
        self.model_picker.look_at(origin);
    }

    /// Opens the Workspace Picker for `purpose`, on the Server that purpose
    /// chooses on, and answers the listing it needs. For a Move the Workspace
    /// the open Session works in is the one marked as current.
    pub fn open_workspace_picker(
        &mut self,
        purpose: DestinationPurpose,
    ) -> crate::workspaces::WorkspaceListRequest {
        let moving_from = match &purpose {
            DestinationPurpose::Landing(_) => None,
            DestinationPurpose::Move { session } => self
                .open
                .snapshot()
                .filter(|_| self.open.reference() == Some(session))
                .map(|snapshot| snapshot.session.workspace.clone()),
        };
        self.workspace_picker.open(purpose, moving_from)
    }

    /// The Server the Worktree Selector reads: the Session's it Moves, or the
    /// Landing's.
    pub fn worktree_picker_origin(&self) -> &Origin {
        match self.worktree_picker.purpose() {
            Some(DestinationPurpose::Move { session }) => &session.origin,
            _ => &self.landing_origin,
        }
    }

    /// The Server `surface`'s resolution is asked of: the open Session's for
    /// where it might Move, and the Landing's for everything else.
    pub fn resolution_origin(&self, surface: WorkspaceResolutionSurface) -> &Origin {
        if surface.moves_a_session() {
            self.open_origin()
        } else {
            &self.landing_origin
        }
    }

    /// What beginning anew does to the resolutions still on their way, `/new`
    /// asked for where the reader is now.
    pub fn beginning_anew(&self) -> LettingGo {
        if self.open.route().is_some() {
            LettingGo::RouteLeft
        } else {
            LettingGo::BegunAnew
        }
    }

    /// The Workspace the Directory Browser's choice is made from: that of the
    /// Session it would Move, and otherwise the Landing's where the browser
    /// lists that one's Server.
    pub fn directory_browser_workspace(&self) -> Option<&Workspace> {
        match self.directory_browser.purpose() {
            Some(DestinationPurpose::Move { session }) => self
                .open
                .projection()
                .filter(|_| self.open.reference() == Some(session))
                .map(|open| &open.snapshot().session.workspace),
            _ => (*self.directory_browser.server() == self.landing_origin)
                .then(|| self.landing.workspace()),
        }
    }

    /// The effective value of every Setting, as the Server last pushed it.
    pub fn settings(&self) -> &EffectiveSettings {
        &self.settings
    }

    /// Whether the Server has pushed its Settings yet.
    pub fn settings_received(&self) -> bool {
        self.settings_received
    }

    /// The dotted keys a Config Document pins.
    pub fn pinned_settings(&self) -> &[String] {
        &self.pinned_settings
    }

    /// The Config Document pinning `key`, if any.
    pub fn pinned_document(&self, key: &str) -> Option<&Path> {
        self.pinned_documents.get(key).map(PathBuf::as_path)
    }

    /// Whether a Config Document pins `key` (including when pinned to its own
    /// built-in default).
    pub fn is_pinned(&self, key: &str) -> bool {
        self.pinned_document(key).is_some()
    }

    /// The Config Document diagnostics from the latest Settings snapshot.
    pub fn settings_diagnostics(&self) -> &[SettingsDiagnostic] {
        &self.settings_diagnostics
    }

    /// Takes a freshly pushed effective-settings snapshot as the whole truth
    /// about what every Setting is worth, which is what makes an edit's round
    /// trip — and not the keystroke that started it — move what a Setting
    /// governs. Answers the problems the Server found in its configuration and
    /// any Notification withdrawals owed by `notifications.events` narrowing.
    pub(crate) fn take_settings(
        &mut self,
        snapshot: SettingsSnapshot,
    ) -> (Vec<SettingsDiagnostic>, Vec<NotificationChange>) {
        // A change to `transcript.defaultFoldPosture` or `transcript.groups`
        // refolds every Session view this Client holds at once, the open
        // Transcript included, giving up the manual folds the reader had made
        // on that axis. Unchanged fold Settings leave those folds intact. An
        // Active Command also stops growing by itself once the Setting that
        // grew it is off.
        let previous_fold_posture = self.settings.transcript.default_fold_posture;
        let previous_groups = self.settings.transcript.groups;
        if self.settings.serving.enabled && !snapshot.settings.serving.enabled {
            self.cancel_invite_ways();
        }
        self.settings = snapshot.settings;
        self.settings_received = true;
        self.pinned_settings = snapshot.pinned.keys().cloned().collect();
        self.pinned_documents = snapshot.pinned;
        self.settings_diagnostics = snapshot.diagnostics.clone();
        if self.settings.transcript.default_fold_posture != previous_fold_posture {
            let posture = self.settings.transcript.default_fold_posture;
            for view in self.views.values() {
                view.refold_activities(posture);
            }
        }
        if self.settings.transcript.groups != previous_groups {
            let groups = self.settings.transcript.groups;
            for view in self.views.values() {
                view.refold_groups(groups);
            }
        }
        if self
            .settings
            .transcript
            .command_auto_expand
            .after_millis()
            .is_none()
        {
            for view in self.views.values() {
                view.clear_automatic_promotions();
            }
        }
        let withdrawals = self
            .notifications
            .reconcile_setting(self.settings.notifications.events);
        (snapshot.diagnostics, withdrawals)
    }

    /// The Session view `session` names, where this Client holds one.
    pub fn view(&self, session: &SessionReference) -> Option<&SessionView> {
        self.views.get(session)
    }

    /// The Session view `session` names, opened at the posture the Settings
    /// in force ask for if this Client holds none yet.
    pub fn hold_view(&mut self, session: SessionReference) -> &SessionView {
        let transcript = &self.settings.transcript;
        self.views
            .entry(session)
            .or_insert_with(|| SessionView::opening_at(transcript))
    }

    /// Lets go of the Session view `session` names, and the reader's
    /// disclosure with it.
    pub(crate) fn drop_view(&mut self, session: &SessionReference) {
        self.views.remove(session);
        self.dismissed_interventions.remove(session);
        self.questionnaires.discard_session(session);
        if self.open.reference() == Some(session) {
            self.clear_file_change_diffs();
            self.approvals.close();
            self.intervention_armed_until = None;
        }
    }

    /// The plan of the open Session's Transcript, as the model keeps it.
    pub fn transcript_plan(&self) -> &TranscriptPlanner {
        &self.transcript_plan
    }

    /// Which plan of what the main view draws a Client's drawing of it is
    /// made from: it moves whenever that is replaced whole.
    pub fn transcript_generation(&self) -> u64 {
        self.transcript_generation
    }

    /// What the main view draws is replaced whole.
    fn renew_transcript(&mut self) {
        self.transcript_generation = self.transcript_generation.wrapping_add(1);
    }

    /// Takes one event of the Client's own Server's lifecycle, heard from
    /// `origin`; an event from any other Origin is not its to take.
    pub(crate) fn take_lifecycle(&mut self, origin: &Origin, event: &ManagedEvent) -> Lifecycle {
        self.connection.take_lifecycle(origin, event)
    }

    /// Takes what an Origin-stamped catalog event says of that Origin's
    /// reachability.
    pub(crate) fn take_origin_reachability(&mut self, origin: &Origin, event: &ManagedEvent) {
        self.connection.take_origin_reachability(origin, event);
    }

    /// Notes a Session `origin`'s catalog says was deleted, so nothing offers
    /// the way into it again.
    pub(crate) fn take_departure(&mut self, origin: &Origin, event: &ManagedEvent) {
        if let ManagedEvent::SessionDeleted(deleted) = event {
            self.departed
                .insert(SessionReference::new(origin.clone(), deleted.session_id));
        }
    }

    /// Whether this Client has heard `session` was deleted.
    pub fn has_departed(&self, session: &SessionReference) -> bool {
        self.departed.contains(session)
    }

    /// An Origin answers again, or is past recovering.
    pub(crate) fn end_recovery(&mut self, origin: &Origin) {
        self.login_recovery.retries.retain(|(o, _)| o != origin);
        self.connection.end_recovery(origin);
    }

    /// Advances a recovering Remote past the 1-second threshold to subdued
    /// `"Reconnecting"`.
    pub(crate) fn present_reconnecting(&mut self, origin: &Origin) {
        self.connection.present_reconnecting(origin);
    }

    /// Marks or clears session-only refresh (`"Refreshing session"`) on a
    /// working connection.
    pub fn set_session_refreshing(&mut self, origin: Origin, refreshing: bool) {
        self.connection.set_session_refreshing(origin, refreshing);
    }

    /// One Origin's loss has outlived its grace and becomes the reader's to
    /// see.
    pub(crate) fn present_recovery(&mut self, origin: &Origin) {
        self.connection.present_recovery(origin);
    }

    /// The Remote the open Session lives on, or, where none is open, the one
    /// the Landing stands on, once its loss has outlived its grace and is the
    /// reader's to see, with the schedule its recovery is on. A Session may be
    /// open on another Server than the Landing stands on, which stays live
    /// beside it, so the banner answers for where the open Session lives. That is narrower than the glossary's Unreachable, which
    /// [`Connection::is_unreachable`] answers from the first failed attempt:
    /// this is what a banner draws, so a momentary drop draws nothing. Nothing
    /// is answered for a Remote the client has left, nor for the Client's own
    /// Server, whose loss stands the whole frame down instead.
    pub fn unreachable_remote(&self) -> Option<UnreachableRemote<'_>> {
        let origin = self.open_origin();
        let recovery = self.connection.presented_recovery(origin)?;
        Some(UnreachableRemote {
            name: origin.remote_name()?,
            recovery,
        })
    }

    /// Where the open Session lives, and otherwise the Landing: the Origin
    /// whatever a Client reads of the open Session answers for — its banner,
    /// the names its Server's catalog gives its Provider and Model, and the
    /// word that its Server is newer than this Client. A remote Subagent opened
    /// inside a tree spanning Servers lives apart from the Landing.
    pub fn open_origin(&self) -> &Origin {
        self.open
            .route()
            .map_or(&self.landing_origin, |route| &route.origin)
    }

    /// Whether the Remote the Landing stands on is Unreachable.
    pub fn landing_is_unreachable(&self) -> bool {
        self.connection.is_unreachable(&self.landing_origin)
    }

    /// Whether the open Session's Origin is an Unreachable Remote.
    pub fn open_session_is_unreachable(&self) -> bool {
        self.open_session_unreachable_remote().is_some()
    }

    /// Whether an explicit retry attempt for `origin` is currently in flight.
    pub fn is_origin_retrying(&self, origin: &Origin) -> bool {
        self.connection.is_retrying(origin)
    }

    /// Notes that the reader explicitly asked to retry reaching `origin` now.
    pub fn begin_retry_origin(&mut self, origin: &Origin) {
        self.connection.begin_retry(origin);
    }

    /// Immediately presents `origin`'s recovery if it is waiting out its
    /// 1-second grace period — as when an act is refused inside the grace.
    pub fn present_recovery_now(&mut self, origin: &Origin) {
        self.connection.present_recovery_now(origin);
    }

    /// Refuses an act bound for `origin` if `origin` is an Unreachable Remote:
    /// ends any remaining 1-second grace so the standing unreachable line shows
    /// at once, records the refusal on the composer line (to clear silently
    /// when `origin` answers), and returns the refusal words.
    pub fn refuse_origin_if_unreachable(&mut self, origin: &Origin) -> Option<String> {
        let refusal = self.connection.unreachable_refusal(origin)?;
        self.connection.present_recovery_now(origin);
        self.submissions.say_unreachable(origin, refusal.clone());
        Some(refusal)
    }

    /// Refuses an act bound for the Landing's Origin if it is an Unreachable
    /// Remote; see [`Self::refuse_origin_if_unreachable`].
    pub fn refuse_landing_if_unreachable(&mut self) -> Option<String> {
        let origin = self.landing_origin.clone();
        self.refuse_origin_if_unreachable(&origin)
    }

    /// Refuses an act bound for the open Session when its Origin is an
    /// Unreachable Remote, ending any remaining 1-second grace and saying why
    /// on the composer line.
    pub fn refuse_open_session_if_unreachable(&mut self) -> Option<String> {
        let origin = self.open.route()?.origin.clone();
        self.refuse_origin_if_unreachable(&origin)
    }

    /// Refuses a Semantic Command offered to `client` whose reach is
    /// [`crate::commands::SemanticReach::Origin`] when the Server its work
    /// travels to — the open Session's for what acts on it, the Landing's
    /// otherwise — is an Unreachable Remote. Commands owned by another Client
    /// (such as a TUI-only command asked of the desktop app) are skipped so
    /// they keep their client-ownership sentence instead.
    pub fn refuse_command_if_unreachable(
        &mut self,
        id: crate::commands::SemanticCommandId,
        client: shaman_protocol::ClientKind,
    ) -> Option<String> {
        if !crate::commands::descriptor(id).offered_to(client) {
            return None;
        }
        let origin = self.origin_bound_for(id)?.clone();
        self.refuse_origin_if_unreachable(&origin)
    }

    /// Refuses a submitted composer draft naming a slash command offered to
    /// `client` whose reach is [`crate::commands::SemanticReach::Origin`] when
    /// the Server its work travels to is an Unreachable Remote, reusing the
    /// catalog's canonical slash-command matcher (ADR-0084).
    pub fn refuse_slash_if_unreachable(
        &mut self,
        draft: &str,
        client: shaman_protocol::ClientKind,
    ) -> Option<String> {
        let id = crate::commands::slash_command_invocation(draft)?;
        self.refuse_command_if_unreachable(id, client)
    }

    /// Refuses attaching a dropped or pasted picture when the target Origin is
    /// an Unreachable Remote, ending any remaining 1-second grace and returning
    /// the refusal words.
    pub fn refuse_picture_if_unreachable(&mut self) -> Option<String> {
        let target = self
            .open
            .route()
            .map(|route| route.origin.clone())
            .unwrap_or_else(|| self.landing_origin.clone());
        let refusal = self.connection.unreachable_picture_refusal(&target)?;
        self.connection.present_recovery_now(&target);
        self.submissions.say_unreachable(&target, refusal.clone());
        Some(refusal)
    }

    /// The Session `session_id` names in the main view: the open Session,
    /// where it is that one, and otherwise the claim standing on the Landing's
    /// Server.
    fn named_in_view(&self, session_id: SessionId) -> SessionReference {
        self.open
            .route()
            .filter(|open| open.session_id == session_id)
            .cloned()
            .unwrap_or_else(|| self.on_landing_origin(session_id))
    }

    /// The Session `session_id` names on the Landing's Server.
    pub fn on_landing_origin(&self, session_id: SessionId) -> SessionReference {
        SessionReference::new(self.landing_origin.clone(), session_id)
    }

    /// Carries the main view into `target` at once, before anything of it
    /// has loaded, at `now`: while `target`'s Remote is Unreachable it waits
    /// for that Remote to answer instead of showing Loading; otherwise it
    /// says it is loading once it has been on its way for its quiet time.
    pub(crate) fn open_route(&mut self, target: SessionReference, now: Instant) {
        if self.open.route() != Some(&target) {
            self.clear_file_change_diffs();
            self.approvals.close();
            self.questionnaires.hide();
            self.intervention_armed_until = None;
        }
        let remote_unreachable = self.connection.is_unreachable(&target.origin);
        if remote_unreachable {
            self.connection.present_recovery(&target.origin);
        }
        self.open
            .open_route(target, now + self.opening_loading_delay, remote_unreachable);
        self.look_from_view();
    }

    /// Has a Session on its way open say nothing for `delay` before it says
    /// it is loading, in place of [`OPENING_LOADING_DELAY`]: what a test
    /// passes so it waits out nothing.
    pub fn set_opening_loading_delay(&mut self, delay: Duration) {
        self.opening_loading_delay = delay;
    }

    /// Leaves the Session the main view had open, and answers whether there
    /// was one.
    pub(crate) fn leave_route(&mut self) -> bool {
        if let Some(left) = self.open.route().cloned() {
            self.notifications.on_leave_session(&left);
        }
        self.clear_file_change_diffs();
        self.approvals.close();
        self.questionnaires.hide();
        self.intervention_armed_until = None;
        let left = self.open.leave_route();
        self.look_from_view();
        left
    }

    /// Passes over what the open Session's stream sends until a Session
    /// attaches.
    pub(crate) fn block_session_events(&mut self) {
        self.open.block_events();
    }

    /// Takes what the open Session's stream sends again.
    pub(crate) fn unblock_session_events(&mut self) {
        self.open.unblock_events();
    }

    /// Keeps the open route while saying why it could not hydrate.
    pub(crate) fn fail_opening(&mut self, error: &str) {
        self.open.fail_opening(error);
    }

    /// Takes an event from the open Session's stream, on the Server its route
    /// names, and says what it came to.
    pub(crate) fn take_session_event(
        &mut self,
        event: SessionEvent,
    ) -> Result<SessionEventTaken, UpdateRefused> {
        // Any claim this client was drawing is answered by a Session arriving,
        // whether or not it is the one the claim was for; and it is let go of
        // before that Session is taken, so the Landing it gives back is taken
        // while the Landing's own composer is the one in view.
        if self.session_event_releases_claim(&event) {
            self.release_claim();
        }
        let posture_landed = match &event {
            SessionEvent::Snapshot(_) => true,
            SessionEvent::Updated(update) => update
                .changes
                .iter()
                .any(|change| matches!(change, SessionChange::ApprovalPostureChanged { .. })),
            SessionEvent::Refreshing => false,
        };
        let taken = self.open.take_event(&self.landing_origin, event)?;
        self.look_from_view();
        if posture_landed && let Some(reference) = self.open.reference() {
            if self
                .posture_in_flight
                .as_ref()
                .is_some_and(|(in_flight_session, _)| in_flight_session == reference)
            {
                self.posture_in_flight = None;
            }
            if self
                .posture_failed
                .as_ref()
                .is_some_and(|(failed_session, _)| failed_session == reference)
            {
                self.posture_failed = None;
            }
        }
        // A Session landing as the main view's is held as a view from then on,
        // and what is drawn of it is drawn afresh.
        if let Some(hydrated) = &taken.hydrated {
            if hydrated.replaced_another {
                self.clear_file_change_diffs();
                self.approvals.close();
                self.questionnaires.hide();
                self.intervention_armed_until = None;
            } else {
                self.reconcile_diff_sheet_selection();
            }
            self.hold_view(hydrated.reference.clone());
            self.renew_transcript();
        }
        // A Turn beginning folds away again every settled Turn the reader had
        // opened, so the work under way is what stands open.
        if taken.turn_began
            && let Some(reference) = self.open.reference().cloned()
        {
            self.hold_view(reference).refold_expanded_turns();
        }
        Ok(taken)
    }
}
impl ClientModel {
    pub fn report_removal(&mut self, message: String) {
        self.say(message.clone());
        self.access_reading.removal_report = Some(message);
    }

    pub fn access_reading(&self) -> &AccessFlow {
        &self.access_reading
    }

    pub fn machines(&self) -> Vec<crate::access::MachineAccess<'_>> {
        self.access_reading()
            .machines(self.peers(), self.remotes().listed())
    }

    /// Resolve the opener against saved local pairings, including a child
    /// session on a different machine than the landing's.
    pub fn access_target(
        &self,
        target: crate::access::AccessTarget<'_>,
    ) -> Option<crate::access::MachineAccess<'_>> {
        use crate::access::AccessTarget;
        self.machines().into_iter().find(|machine| match target {
            AccessTarget::Machines => true,
            AccessTarget::Inbound => machine.peer.is_some(),
            AccessTarget::Session(origin) => machine
                .remotes
                .iter()
                .any(|remote| Some(remote.name.as_str()) == origin.remote_name()),
        })
    }
}

#[derive(Clone, Debug)]
enum EstablishedIdentity {
    Known(String),
    Lost,
}
