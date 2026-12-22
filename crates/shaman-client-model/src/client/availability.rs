//! Whether a listed Semantic Command can act as things stand, and which of a
//! toggle command's two titles holds right now.
//!
//! One function ([`ClientModel::command_availability`]) answers for every
//! listed command across both Clients, so the Command Palette's dimmed rows,
//! the macOS menu bar's dimmed items, and the refusal on the composer line
//! when a chord or Slash Command is pressed anyway all agree on the exact same
//! sentence.

use shaman_protocol::{
    Activity, AgentSelection, ClientKind, FoldPosture, GroupPosture, ModelAvailability,
    ModelDescriptor, ModelOptionKind, ModelOptionRole, ModelOptionValue, Origin, SessionStatus,
    TurnStatus,
};

use super::{ClientModel, operates_sessions};
use crate::keys::FocusedSurface;
use crate::{
    commands::{SemanticCommandId, SemanticReach, descriptor, tui_command_unavailable_message},
    compaction::compaction_refusal_text,
    landing::CHOOSE_WORKSPACE,
    model_picker::PostureCycle,
    transcript::Grouping,
};

#[cfg(test)]
mod tests;

/// Whether a listed Semantic Command can act as things stand, or why it cannot
/// in one sentence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandAvailability {
    /// The command can act right now.
    Available,
    /// The command cannot act right now; the string is the sentence shown on a
    /// dimmed Command Palette row and on the composer line when invoked anyway.
    Unavailable(String),
}

impl CommandAvailability {
    /// Whether the command can act right now.
    pub const fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// The refusal sentence when unavailable, or `None` when available.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Unavailable(reason) => Some(reason),
        }
    }
}

/// Why `/move` is refused on a Session whose Provider, as its Origin's
/// catalog declares it, cannot Move one of its Sessions.
pub const CANNOT_MOVE: &str =
    "This provider does not support moving a session to another directory";

/// What a Client supplies beside [`ClientModel`] when asking whether a listed
/// Semantic Command can act: the few facts that live in the Client's own half
/// (which Client is asking, which platform it runs on, the cached Model
/// descriptor for reasoning effort, and whether the open Session stands in its
/// Server's Sidekick Workspace).
#[derive(Clone, Debug)]
pub struct AvailabilityContext<'a> {
    /// Which kind of Client is asking.
    pub client: ClientKind,
    /// Which platform the Client is running on (injectable in cross-platform
    /// tests and desktop scenes).
    pub platform: crate::chord::Platform,
    /// Whether the open Session stands in its Server's Sidekick Workspace,
    /// which makes it a Sidekick's (one that never Moves).
    pub in_sidekick_workspace: bool,
    /// The Model descriptor for the current Agent Selection, where the Client
    /// has cached it from the Model catalog.
    pub current_model: Option<&'a ModelDescriptor>,
}

impl Default for AvailabilityContext<'_> {
    fn default() -> Self {
        Self::for_client(ClientKind::Desktop)
    }
}

impl<'a> AvailabilityContext<'a> {
    /// Context for `client` with no optional Client-side facts populated.
    pub const fn for_client(client: ClientKind) -> Self {
        Self {
            client,
            platform: crate::chord::Platform::current(),
            in_sidekick_workspace: false,
            current_model: None,
        }
    }

    /// Context for the TUI.
    pub const fn for_tui() -> Self {
        Self::for_client(ClientKind::Tui)
    }

    /// Context for the desktop app.
    pub const fn for_desktop() -> Self {
        Self::for_client(ClientKind::Desktop)
    }

    /// Overrides the platform this context evaluates platform-gated commands
    /// against.
    #[must_use]
    pub const fn with_platform(mut self, platform: crate::chord::Platform) -> Self {
        self.platform = platform;
        self
    }
}

/// The Client-owned visibility flags needed to pick between a toggle command's
/// two titles (`Show sidebar` / `Hide sidebar`, `Show aside` / `Hide aside`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PaneVisibility {
    pub sidebar_shown: bool,
    pub aside_shown: bool,
}

impl ClientModel {
    /// Whether the open Session has any pending, answerable Questionnaire on
    /// an active Turn (and not held by an Unreachable Remote).
    pub fn has_pending_questionnaire(&self) -> bool {
        if self.interventions_are_out_of_reach() {
            return false;
        }
        let Some(snapshot) = self.open.snapshot() else {
            return false;
        };
        snapshot.activities.iter().any(|activity| {
            matches!(
                activity,
                Activity::Questionnaire {
                    outcome,
                    turn_id,
                    ..
                } if outcome.is_answerable()
                    && snapshot
                        .turns
                        .iter()
                        .any(|turn| turn.id == *turn_id && turn.status == TurnStatus::Active)
            )
        })
    }

    /// Whether the open Session has any pending Intervention (Approval or
    /// Questionnaire) that is not held by an Unreachable Remote.
    pub fn has_pending_intervention(&self) -> bool {
        !self.pending_approvals().is_empty() || self.has_pending_questionnaire()
    }

    /// Why the open Session's Provider, as its Origin's catalog declares it,
    /// refuses a Compaction asked now, carrying instructions or not, in the
    /// words the reader is shown; `None` where it would take one, or no
    /// Session with a Provider is open.
    pub(crate) fn compaction_refusal(&self, with_instructions: bool) -> Option<String> {
        let refusal = self
            .open_session_capabilities()?
            .manual_compaction
            .refusal(with_instructions)?;
        let provider = self.open_session_provider_name();
        Some(compaction_refusal_text(refusal, provider.as_deref()))
    }

    /// Whether the open Session is currently Working (an active Turn or an
    /// active Subagent in its subtree).
    pub fn open_session_is_working(&self) -> bool {
        self.open.snapshot().is_some_and(|snapshot| {
            snapshot.working_since().is_some() || snapshot.session.status == SessionStatus::Active
        })
    }

    /// Whether `session` (the open Session or any listed row) is currently
    /// Working.
    pub fn session_is_working(&self, session: &shaman_protocol::SessionReference) -> bool {
        if self.open.reference() == Some(session) && self.open_session_is_working() {
            return true;
        }
        self.sidebar.listing().is_working(session)
    }

    /// Why `session` cannot be deleted right now, or `None` when it may be
    /// asked to delete. Unreadable rows are never considered Working or
    /// Subagents, so they may always be deleted.
    pub fn delete_session_refusal(
        &self,
        session: &shaman_protocol::SessionReference,
    ) -> Option<String> {
        if let Some(why) = self.access_on(&session.origin).why_not_operated() {
            return Some(why);
        }
        let is_subagent = (self.open.reference() == Some(session)
            && self.open_session_is_subagent())
            || self
                .sidebar
                .listed_session(session)
                .and_then(|listed| listed.readable())
                .is_some_and(|summary| summary.session.is_subagent());
        if is_subagent {
            return Some("A subagent's session is deleted with its parent".to_owned());
        }
        if self.session_is_working(session) {
            return Some("Stop this session before deleting it".to_owned());
        }
        None
    }

    /// Whether the open Session is a Subagent's Session.
    pub fn open_session_is_subagent(&self) -> bool {
        self.open
            .snapshot()
            .is_some_and(|snapshot| snapshot.session.is_subagent())
    }

    /// Whether the open Session is currently settled on the settled shelf, as
    /// the Sidebar's listing knows it.
    pub fn open_session_is_settled(&self) -> bool {
        self.open
            .reference()
            .and_then(|reference| self.sidebar.listed_session(reference))
            .is_some_and(|listed| listed.settled_at().is_some())
    }

    /// Whether the draft currently in view holds at least one Collapsed Paste.
    pub fn draft_in_view_has_collapsed_paste(&self) -> bool {
        let key = self.draft_in_view();
        self.drafts
            .get(&key)
            .is_some_and(|draft| draft.bindings().has_pastes())
    }

    /// The title `id` displays right now for `client`: for a listed command
    /// whose act undoes itself, whichever of its two titles holds; for a
    /// command with a desktop-specific title on desktop, that title; otherwise
    /// its catalog title.
    pub fn command_title(
        &self,
        id: SemanticCommandId,
        client: ClientKind,
        panes: PaneVisibility,
    ) -> &'static str {
        self.command_title_with_focus(id, client, panes, self.focused_surface())
    }

    pub(crate) fn command_title_with_focus(
        &self,
        id: SemanticCommandId,
        client: ClientKind,
        panes: PaneVisibility,
        focus: FocusedSurface,
    ) -> &'static str {
        let command = descriptor(id);
        if let Some(listed) = command.listed
            && let Some(toggle) = listed.toggle_titles
        {
            let active = match id {
                SemanticCommandId::SessionSettle => self.open_session_is_settled(),
                SemanticCommandId::SidebarToggle
                    if client == ClientKind::Tui
                        && panes.sidebar_shown
                        && focus != FocusedSurface::Sidebar =>
                {
                    return "Focus sidebar";
                }
                SemanticCommandId::AsideToggle
                    if client == ClientKind::Tui
                        && panes.aside_shown
                        && focus != FocusedSurface::Aside
                        && (self.open().route().is_some() || self.provisional().is_some()) =>
                {
                    return "Focus aside";
                }
                SemanticCommandId::SidebarToggle => panes.sidebar_shown,
                SemanticCommandId::AsideToggle => panes.aside_shown,
                SemanticCommandId::TranscriptFoldsToggle => self.open_fold_posture_is_open(),
                SemanticCommandId::TranscriptGroupsToggle => self.open_group_posture_is_open(),
                _ => false,
            };
            return if active {
                toggle.to_disable
            } else {
                toggle.to_enable
            };
        }
        command.title_for(client)
    }

    /// Whether the open Session's fold posture is currently expanded-by-default
    /// (falling back to the `transcript.defaultFoldPosture` Setting when no
    /// view is held).
    fn open_fold_posture_is_open(&self) -> bool {
        match self
            .open
            .reference()
            .and_then(|reference| self.views.get(reference))
        {
            Some(view) => view.fold_posture_is_open(),
            None => self.settings.transcript.default_fold_posture == FoldPosture::Expanded,
        }
    }

    /// Whether the open Session's group posture is currently
    /// expanded-by-default (falling back to the `transcript.groups` Setting
    /// when no view is held).
    fn open_group_posture_is_open(&self) -> bool {
        match self
            .open
            .reference()
            .and_then(|reference| self.views.get(reference))
        {
            Some(view) => view.group_posture_is_open(),
            None => self.settings.transcript.groups == GroupPosture::Expanded,
        }
    }

    /// Answers whether `id` can act as things stand, or why it cannot in one
    /// sentence.
    ///
    /// Every listed Semantic Command has an explicit case here; commands whose
    /// reach is [`SemanticReach::Origin`] are also unavailable whenever the
    /// Remote their work travels to is Unreachable — the open Session's for
    /// what acts on it, the Landing's otherwise — with the sentence the TUI
    /// already says.
    pub fn command_availability(
        &self,
        id: SemanticCommandId,
        ctx: &AvailabilityContext<'_>,
    ) -> CommandAvailability {
        let availability = self.command_requirements(id, ctx);
        if ctx.client != ClientKind::Tui || !availability.is_available() {
            return availability;
        }
        if descriptor(id).is_listed()
            && self.is_subagent_session()
            && operates_sessions(id)
            && !matches!(
                id,
                SemanticCommandId::ApprovalOpen | SemanticCommandId::QuestionnaireOpen
            )
        {
            return CommandAvailability::Unavailable(
                "This command is unavailable in a subagent session".to_owned(),
            );
        }
        if self.selection_update_pending()
            && matches!(
                id,
                SemanticCommandId::SessionNew
                    | SemanticCommandId::SessionSidekick
                    | SemanticCommandId::SessionList
            )
        {
            return CommandAvailability::Unavailable(
                "Wait for the agent selection to finish changing".to_owned(),
            );
        }
        availability
    }

    fn command_requirements(
        &self,
        id: SemanticCommandId,
        ctx: &AvailabilityContext<'_>,
    ) -> CommandAvailability {
        let command = descriptor(id);
        // Client ownership first: a TUI-only command is never available in the
        // desktop app (and a desktop-only command never in the TUI), even if a
        // Remote happens to be Unreachable.
        match (command.only, ctx.client) {
            (Some(ClientKind::Tui), ClientKind::Desktop) => {
                return CommandAvailability::Unavailable(
                    tui_command_unavailable_message(id).unwrap_or_else(|| {
                        format!("{} is only available in the terminal", command.title)
                    }),
                );
            }
            (Some(ClientKind::Desktop), ClientKind::Tui) => {
                return CommandAvailability::Unavailable(format!(
                    "{} is only available in the desktop app",
                    command.title
                ));
            }
            _ => {}
        }

        if !command.offered_on(ctx.platform) {
            return CommandAvailability::Unavailable(format!(
                "{} is only available on Windows",
                command.title
            ));
        }

        // Any command whose work travels to a Server waits while that Remote is
        // Unreachable: the open Session's, for what acts on it, and the
        // Landing's for the rest.
        if let Some(refusal) = self
            .origin_bound_for(id)
            .and_then(|origin| self.connection.unreachable_refusal(origin))
        {
            return CommandAvailability::Unavailable(refusal);
        }
        // Nor is one asked of a Remote that does not let this side do it.
        if let Some(why) = self.why_command_not_allowed(id) {
            return CommandAvailability::Unavailable(why);
        }

        match id {
            // Always available once reachability (above) passes.
            SemanticCommandId::SessionNew
            | SemanticCommandId::SessionSidekick
            | SemanticCommandId::SessionList
            | SemanticCommandId::WorkspaceList
            | SemanticCommandId::WorkspaceBrowse
            | SemanticCommandId::CommandPaletteOpen
            | SemanticCommandId::SidebarToggle
            | SemanticCommandId::AsideToggle
            | SemanticCommandId::SidebarScopeChoose
            | SemanticCommandId::MetricsShow
            | SemanticCommandId::IssuesToggle
            | SemanticCommandId::NetworkMapToggle
            | SemanticCommandId::NetworkMapBack
            | SemanticCommandId::NetworkMapForward
            | SemanticCommandId::NetworkMapSearch
            | SemanticCommandId::NetworkMapZoomIn
            | SemanticCommandId::NetworkMapZoomOut
            | SemanticCommandId::NetworkMapFitAll
            | SemanticCommandId::NetworkMapResetLayout
            | SemanticCommandId::NetworkMapCentre
            | SemanticCommandId::NetworkMapFocusSelection
            | SemanticCommandId::NetworkMapShowGraph
            | SemanticCommandId::NetworkMapShowList
            | SemanticCommandId::TranscriptFocus
            | SemanticCommandId::SettingsOpen
            | SemanticCommandId::SettingsIntegrationsOpen
            | SemanticCommandId::UpdateOpen
            | SemanticCommandId::UpdateCheck
            | SemanticCommandId::WslOpen
            | SemanticCommandId::ServerRestart
            | SemanticCommandId::ApplicationExit => CommandAvailability::Available,

            SemanticCommandId::SessionSettle => self.require_open_session(
                "This session has not started yet, so it cannot be settled",
                "Open a session to settle it",
            ),
            SemanticCommandId::SessionUnsettle => self.require_open_session(
                "This session has not started yet, so it cannot be unsettled",
                "Open a session to unsettle it",
            ),
            SemanticCommandId::SessionRename => self.require_open_session(
                "This session has not started yet, so it cannot be renamed",
                "Open a session to rename it",
            ),
            SemanticCommandId::SessionMove => {
                if let CommandAvailability::Unavailable(reason) = self.require_open_session(
                    "This session has not started yet, so it has nowhere to move from",
                    "Open a session to move it",
                ) {
                    return CommandAvailability::Unavailable(reason);
                }
                if ctx.in_sidekick_workspace {
                    return CommandAvailability::Unavailable(
                        "A sidekick's session never moves: the sidekick workspace is what makes it one"
                            .to_owned(),
                    );
                }
                if self
                    .open_session_capabilities()
                    .is_some_and(|capabilities| !capabilities.supports_move)
                {
                    return CommandAvailability::Unavailable(CANNOT_MOVE.to_owned());
                }
                CommandAvailability::Available
            }
            SemanticCommandId::SessionDelete => {
                if let CommandAvailability::Unavailable(reason) = self.require_open_session(
                    "This session has not started yet, so there is nothing to delete",
                    "Open a session to delete it",
                ) {
                    return CommandAvailability::Unavailable(reason);
                }
                if self.open_session_is_subagent() {
                    return CommandAvailability::Unavailable(
                        "A subagent's session is deleted with its parent".to_owned(),
                    );
                }
                if self.open_session_is_working() {
                    return CommandAvailability::Unavailable(
                        "Stop this session before deleting it".to_owned(),
                    );
                }
                CommandAvailability::Available
            }
            SemanticCommandId::SessionCompact => {
                if let CommandAvailability::Unavailable(reason) = self.require_open_session(
                    "This session has not started yet, so there is nothing to compact",
                    "Open a session to compact its context",
                ) {
                    return CommandAvailability::Unavailable(reason);
                }
                if self.open_session_is_subagent() {
                    return CommandAvailability::Unavailable(
                        "A subagent's context is compacted only when its provider chooses to"
                            .to_owned(),
                    );
                }
                if let Some(refusal) = self.compaction_refusal(false) {
                    return CommandAvailability::Unavailable(refusal);
                }
                // Compacting begins a Turn under the Session's own posture.
                if let Some(above) = self.open_above_ceiling() {
                    return CommandAvailability::Unavailable(above.words);
                }
                CommandAvailability::Available
            }
            SemanticCommandId::SessionContext => self.require_open_session(
                "This session has not started yet, so nothing fills its context",
                "Open a session to see what fills its context",
            ),
            SemanticCommandId::VisualSaveHtml => {
                if let CommandAvailability::Unavailable(reason) = self.require_open_session(
                    "This session has not started yet, so there is no visual to export",
                    "Open a session to export a visual",
                ) {
                    return CommandAvailability::Unavailable(reason);
                }
                if self
                    .open
                    .snapshot()
                    .is_none_or(|snapshot| crate::visuals::SessionVisuals::of(snapshot).is_empty())
                {
                    return CommandAvailability::Unavailable(
                        "No published visuals in this session".to_owned(),
                    );
                }
                CommandAvailability::Available
            }
            SemanticCommandId::VisualViewSource => self.require_open_session(
                "This session has not started yet, so there is no visual source to view",
                "Open a session to view visual source",
            ),
            SemanticCommandId::VisualCopySource => self.require_open_session(
                "This session has not started yet, so there is no visual source to copy",
                "Open a session to copy visual source",
            ),
            SemanticCommandId::QueuedPromptsOpen => {
                if self.queued_ids().is_none_or(|queued| queued.is_empty()) {
                    CommandAvailability::Unavailable("No prompts are queued".to_owned())
                } else {
                    CommandAvailability::Available
                }
            }
            SemanticCommandId::ApprovalOpen => match ctx.client {
                ClientKind::Desktop => {
                    if !self.has_pending_intervention() {
                        CommandAvailability::Unavailable("No intervention is pending".to_owned())
                    } else {
                        CommandAvailability::Available
                    }
                }
                ClientKind::Tui => {
                    if self.pending_approvals().is_empty() {
                        CommandAvailability::Unavailable("No approval is pending".to_owned())
                    } else {
                        CommandAvailability::Available
                    }
                }
            },
            SemanticCommandId::QuestionnaireOpen => {
                if !self.has_pending_questionnaire() {
                    CommandAvailability::Unavailable("No questionnaire is pending".to_owned())
                } else {
                    CommandAvailability::Available
                }
            }
            SemanticCommandId::SubagentBrowse => {
                if !self.has_subagents_to_browse() {
                    CommandAvailability::Unavailable("No subagents are working".to_owned())
                } else {
                    CommandAvailability::Available
                }
            }
            SemanticCommandId::LinksToggle
            | SemanticCommandId::WatchesOpen
            | SemanticCommandId::LinkAdd
            | SemanticCommandId::Watch
            | SemanticCommandId::PullRequestUnwatch => unless(self.links_refusal()),
            SemanticCommandId::GitActionsToggle
            | SemanticCommandId::GitCommit
            | SemanticCommandId::GitPush
            | SemanticCommandId::GitPullRequest
            | SemanticCommandId::GitCommitPush
            | SemanticCommandId::GitCommitPushPullRequest
            | SemanticCommandId::PullRequestCheckout => unless(self.git_refusal()),
            SemanticCommandId::WorktreeList => {
                if self.open.reference().is_some() {
                    CommandAvailability::Unavailable(
                        "Start a new session before choosing a worktree".to_owned(),
                    )
                } else if self.landing_stands_nowhere() {
                    CommandAvailability::Unavailable(CHOOSE_WORKSPACE.to_owned())
                } else {
                    CommandAvailability::Available
                }
            }
            SemanticCommandId::ModelList | SemanticCommandId::ModelOptions => {
                if self.open_session_is_subagent() {
                    let message = match ctx.client {
                        ClientKind::Desktop => "A subagent's model and posture cannot be changed",
                        ClientKind::Tui => "A subagent's model cannot be changed",
                    };
                    CommandAvailability::Unavailable(message.to_owned())
                } else {
                    CommandAvailability::Available
                }
            }
            SemanticCommandId::ModelOptionReasoningCycle => {
                if self.open_session_is_subagent() {
                    return CommandAvailability::Unavailable(
                        "A subagent's reasoning effort cannot be changed".to_owned(),
                    );
                }
                match reasoning_effort_unavailable(
                    ctx.current_model,
                    self.agent_selection().as_ref(),
                ) {
                    Some(reason) => CommandAvailability::Unavailable(reason),
                    None => CommandAvailability::Available,
                }
            }
            SemanticCommandId::ApprovalPostureCycle => match ctx.client {
                ClientKind::Desktop => match self.plan_approval_posture_cycle() {
                    PostureCycle::Unavailable(reason) => CommandAvailability::Unavailable(reason),
                    PostureCycle::Landing(_) | PostureCycle::Session { .. } => {
                        CommandAvailability::Available
                    }
                },
                ClientKind::Tui => {
                    if self.open_session_is_subagent() {
                        return CommandAvailability::Unavailable(
                            "A subagent's approval posture cannot be changed".to_owned(),
                        );
                    }
                    let Some(session) = self.open.projection() else {
                        return CommandAvailability::Unavailable(
                            "Open a session to change its approval posture".to_owned(),
                        );
                    };
                    if session.snapshot().session.approval_posture.is_none() {
                        return CommandAvailability::Unavailable(
                            "This session's provider does not report an approval posture"
                                .to_owned(),
                        );
                    }
                    CommandAvailability::Available
                }
            },
            SemanticCommandId::ApprovalPostureOpen => {
                if self.open_session_is_subagent() {
                    return CommandAvailability::Unavailable(
                        "A subagent's approval posture cannot be changed".to_owned(),
                    );
                }
                if ctx.client == ClientKind::Tui {
                    let Some(session) = self.open.projection() else {
                        return CommandAvailability::Unavailable(
                            "Open a session to change its approval posture".to_owned(),
                        );
                    };
                    if session.snapshot().session.approval_posture.is_none() {
                        return CommandAvailability::Unavailable(
                            "This session's provider does not report an approval posture"
                                .to_owned(),
                        );
                    }
                }
                CommandAvailability::Available
            }
            SemanticCommandId::TranscriptFoldsToggle => {
                if self.open.reference().is_none() {
                    CommandAvailability::Unavailable(
                        "Open a session to toggle transcript folds".to_owned(),
                    )
                } else {
                    CommandAvailability::Available
                }
            }
            SemanticCommandId::TranscriptGroupsToggle => {
                if self.open.reference().is_none() {
                    return CommandAvailability::Unavailable(
                        "Open a session to toggle transcript groups".to_owned(),
                    );
                }
                if Grouping::of(&self.settings.transcript) == Grouping::Off {
                    return CommandAvailability::Unavailable(
                        "Transcript grouping is turned off in settings".to_owned(),
                    );
                }
                CommandAvailability::Available
            }
            SemanticCommandId::ComposerPasteExpand => {
                if self.open_session_is_subagent() {
                    return CommandAvailability::Unavailable(
                        "A subagent's session has no composer".to_owned(),
                    );
                }
                if !self.draft_in_view_has_collapsed_paste() {
                    return CommandAvailability::Unavailable(
                        "The draft has no collapsed paste to expand".to_owned(),
                    );
                }
                CommandAvailability::Available
            }
            SemanticCommandId::RemoteRetry => {
                if self.remote_retry_origin().is_some() {
                    CommandAvailability::Available
                } else if let Some(remote) = self.open_origin().remote_name() {
                    CommandAvailability::Unavailable(format!("{remote} is already answering"))
                } else if self.connection.has_unreachable_remote() {
                    CommandAvailability::Unavailable(
                        "Switch to an unreachable remote to retry it".to_owned(),
                    )
                } else {
                    CommandAvailability::Unavailable("No remote is unreachable".to_owned())
                }
            }
            _ => CommandAvailability::Available,
        }
    }

    /// The Server `id`'s work travels to, where it travels at all: the open
    /// Session's, for a command that acts on the open Session; the one a
    /// picker reads, for a choice made in it; and the Landing's otherwise.
    /// Leaving a Session for the Landing asks nothing of any Server, and the
    /// Landing says how its own stands.
    pub fn origin_bound_for(&self, id: SemanticCommandId) -> Option<&Origin> {
        self.origin_acted_on(id)
            .filter(|_| descriptor(id).reach == SemanticReach::Origin)
    }

    /// The Server `id` acts on, whether or not taking the command asks
    /// anything of it at once. `None` for leaving a Session for the Landing.
    pub(crate) fn origin_acted_on(&self, id: SemanticCommandId) -> Option<&Origin> {
        if let Some(route) = self.open.route() {
            if id == SemanticCommandId::SessionNew {
                return None;
            }
            if acts_on_open_session(id) {
                return Some(&route.origin);
            }
        }
        Some(match id {
            SemanticCommandId::WorktreeSelect => self.worktree_picker_origin(),
            SemanticCommandId::WorkspaceDescriptionEdit
            | SemanticCommandId::WorkspaceDescriptionSave => self.workspace_picker.origin(),
            SemanticCommandId::DirectoryBrowserChoose if self.directory_browser.is_open() => {
                self.directory_browser.server()
            }
            _ => &self.landing_origin,
        })
    }

    /// The Unreachable Remote retrying reaches: the one in view, the open
    /// Session's or else the Landing's. `None` where that is not Unreachable.
    pub fn remote_retry_origin(&self) -> Option<Origin> {
        Some(self.open_origin())
            .filter(|origin| {
                origin.remote_name().is_some() && self.connection.is_unreachable(origin)
            })
            .cloned()
    }

    /// Answers [`CommandAvailability::Available`] when a Session route is open,
    /// or [`CommandAvailability::Unavailable`] with `not_started` while a
    /// Provisional Session is on its way and `none_open` on the Landing.
    fn require_open_session(&self, not_started: &str, none_open: &str) -> CommandAvailability {
        if self.open.reference().is_some() {
            CommandAvailability::Available
        } else if self.provisional().is_some() {
            CommandAvailability::Unavailable(not_started.to_owned())
        } else {
            CommandAvailability::Unavailable(none_open.to_owned())
        }
    }
}

/// What a command is refused with `refusal`, where there is one, comes to.
fn unless(refusal: Option<String>) -> CommandAvailability {
    refusal.map_or(
        CommandAvailability::Available,
        CommandAvailability::Unavailable,
    )
}

/// Whether `id` acts on the open Session, so its work travels to the Server
/// that Session lives on rather than the Landing's.
const fn acts_on_open_session(id: SemanticCommandId) -> bool {
    matches!(
        id,
        SemanticCommandId::ApprovalPostureCycle
            | SemanticCommandId::ApprovalPostureOpen
            | SemanticCommandId::ApprovalPostureSelect
            | SemanticCommandId::ApprovalPostureLowerToCeiling
            | SemanticCommandId::ApprovalOpen
            | SemanticCommandId::ApprovalChoose
            | SemanticCommandId::ApprovalAccept
            | SemanticCommandId::ApprovalAcceptForSession
            | SemanticCommandId::ApprovalDecline
            | SemanticCommandId::ApprovalDeclineAndInterrupt
            | SemanticCommandId::QuestionnaireOpen
            | SemanticCommandId::QuestionnaireSubmit
            | SemanticCommandId::QuestionnaireDecline
            | SemanticCommandId::QueuedPromptsOpen
            | SemanticCommandId::ModelList
            | SemanticCommandId::ModelOptions
            | SemanticCommandId::ModelOptionsApply
            | SemanticCommandId::ModelOptionReasoningCycle
            | SemanticCommandId::SessionDelete
            | SemanticCommandId::SessionSettle
            | SemanticCommandId::SessionUnsettle
            | SemanticCommandId::SessionCompact
            | SemanticCommandId::SessionContext
            | SemanticCommandId::SessionIconChoose
            | SemanticCommandId::SessionRename
            | SemanticCommandId::SessionMove
            | SemanticCommandId::LinksToggle
            | SemanticCommandId::WatchesOpen
            | SemanticCommandId::LinkAdd
            | SemanticCommandId::Watch
            | SemanticCommandId::PullRequestUnwatch
            | SemanticCommandId::GitActionsToggle
            | SemanticCommandId::GitCommit
            | SemanticCommandId::GitPush
            | SemanticCommandId::GitPullRequest
            | SemanticCommandId::GitCommitPush
            | SemanticCommandId::GitCommitPushPullRequest
            | SemanticCommandId::PullRequestCheckout
            | SemanticCommandId::RenameDerive
            | SemanticCommandId::RenameSave
            | SemanticCommandId::IconPickerChoose
            | SemanticCommandId::SubagentStop
            | SemanticCommandId::VisualSaveHtml
            | SemanticCommandId::VisualViewSource
    )
}

fn reasoning_effort_unavailable(
    model: Option<&ModelDescriptor>,
    current: Option<&AgentSelection>,
) -> Option<String> {
    let Some(model) = model else {
        return Some("No concrete model is loaded yet; use /models to choose one".to_owned());
    };
    let mut reasoning = model
        .options
        .iter()
        .filter(|descriptor| descriptor.role == ModelOptionRole::ReasoningEffort);
    let Some(descriptor) = reasoning.next() else {
        return Some(format!(
            "{} has no reasoning effort option",
            model.display_name
        ));
    };
    if reasoning.next().is_some() {
        return Some(format!(
            "{} advertises more than one reasoning effort option",
            model.display_name
        ));
    }
    let ModelOptionKind::Select { choices, default } = &descriptor.kind else {
        return Some(format!(
            "{} has no reasoning effort choices",
            model.display_name
        ));
    };
    let current_choice = current
        .filter(|selection| selection.provider == model.provider && selection.model == model.id)
        .and_then(|selection| {
            selection
                .options
                .iter()
                .find(|option| option.id == descriptor.id)
        })
        .and_then(|option| match &option.value {
            ModelOptionValue::Select { choice } => Some(choice),
            _ => None,
        })
        .unwrap_or(default);
    let has_alternate = choices.iter().any(|choice| {
        choice.availability == ModelAvailability::Available && &choice.id != current_choice
    });
    if !has_alternate {
        return Some(format!(
            "{} has no alternate reasoning effort choice",
            model.display_name
        ));
    }
    None
}
