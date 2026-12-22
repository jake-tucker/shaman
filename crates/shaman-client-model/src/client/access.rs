//! What each Remote lets this side do there, as the model's other parts keep
//! to it (ADR-0106, ADR-0107): which commands are not allowed and why, what
//! may not be sent to a Session, whose Interventions are only shown, and what
//! is let go of where a Remote's Sessions may be read no longer.
//!
//! The words are [`RemoteAccess`]'s. What a Remote allows comes with this
//! machine's Server's listing of its Remotes, and a Remote may refuse its
//! catalog before that listing says why.

use std::time::Instant;

use shaman_protocol::{
    ApprovalPosture, ExecutionDirectory, ExecutionDirectoryStatus, Origin, PeerCapability, Remote,
    RepositoryLocation, ResolvedWorkspace, SessionReference, UpdateApprovalPostureRequest,
    Workspace,
};

use super::ClientModel;
use crate::{
    commands::SemanticCommandId,
    entrance::Applied,
    events::ManagedEvent,
    remote_access::{AboveCeiling, KnownAccess, LandingPosture, RemoteAccess},
};

#[cfg(test)]
mod tests;

impl ClientModel {
    pub fn observe_incoming(&mut self, snapshot: Box<shaman_protocol::LocalConnectivitySnapshot>) {
        self.access_reading.observe_incoming(snapshot);
    }
    pub fn begin_connectivity_check(&mut self, remote: &shaman_protocol::Remote) -> Option<u64> {
        self.access_reading.begin_check(remote)
    }

    pub fn finish_connectivity_check(&mut self, name: &str) {
        self.access_reading.finish_check(name);
    }

    pub fn save_remote(&mut self) -> bool {
        self.access_reading.ready && self.access_reading.editor.submit(self.remotes.listed())
    }

    /// What `origin` lets this side do there. This machine's own Server, and
    /// a Remote that says nothing of it, limit nothing.
    pub fn access_on(&self, origin: &Origin) -> &RemoteAccess {
        self.access.on(origin)
    }

    /// Why the directories of `origin`'s machine may not be browsed, nor
    /// asked after, where they may not.
    pub fn why_browsing_not_allowed(&self, origin: &Origin) -> Option<String> {
        self.access_on(origin)
            .why_not_allowed(PeerCapability::FilesystemRead)
    }

    /// Whether `origin`'s Server can be asked what stands at a directory: it
    /// is within reach, and lets this side ask. Where the Landing stands
    /// there waits to be asked until it can.
    pub fn resolves_places_on(&self, origin: &Origin) -> bool {
        self.why_browsing_not_allowed(origin).is_none() && !self.connection.is_unreachable(origin)
    }

    /// Why `origin`'s usage metrics may not be read, where they may not.
    pub fn why_metrics_not_allowed(&self, origin: &Origin) -> Option<String> {
        self.access_on(origin)
            .why_not_allowed(PeerCapability::UsageRead)
    }

    /// Why no composer stands in view, where none may: the open Transcript is
    /// kept up to date no more, or its Server's Sessions may not be worked
    /// with. It stands in the composer's place, the draft waiting beneath.
    pub fn why_no_composer(&self) -> Option<String> {
        self.transcript_is_stale()
            .or_else(|| self.access_in_view().why_not_operated())
    }

    /// Whether the Landing stands nowhere yet: the Landing's Remote does not
    /// let this side ask what stands at a directory there, and no Workspace it
    /// lists has been chosen. [`CHOOSE_WORKSPACE`] is what it says then.
    ///
    /// [`CHOOSE_WORKSPACE`]: crate::landing::CHOOSE_WORKSPACE
    pub fn landing_stands_nowhere(&self) -> bool {
        self.why_browsing_not_allowed(&self.landing_origin)
            .is_some()
            && !self.landing.remembers(&self.landing_origin)
    }

    /// Where the Landing stands in `workspace` as the Landing's Server lists
    /// it, where that does not let this side ask what stands there: the
    /// directory last worked in there, or else the Workspace's own.
    pub fn workspace_as_listed(&self, workspace: Workspace) -> ResolvedWorkspace {
        let remembered = self
            .landing
            .remembered(&self.landing_origin, &workspace.id)
            .and_then(|remembered| remembered.directory.clone());
        let bare = workspace.repository.as_ref().is_some_and(|repository| {
            matches!(repository.location, RepositoryLocation::Bare { .. })
        });
        let directory = remembered.or_else(|| (!bare).then(|| workspace.path.clone()));
        ResolvedWorkspace {
            execution_status: ExecutionDirectoryStatus::Available,
            execution_directory: directory.map(|path| ExecutionDirectory { path }),
            checkout: None,
            checkouts: Vec::new(),
            workspace,
        }
    }

    /// The Approval Posture the open Session was last seen under, where that
    /// is its own to change: what a refusal of work on it is judged by.
    pub fn held_posture(&self) -> Option<&ApprovalPosture> {
        let session = &self.open.snapshot()?.session;
        if session.is_subagent() {
            return None;
        }
        Some(&session.approval_posture.as_ref()?.value)
    }

    /// What the Server the main view is on lets this side do: the open
    /// Session's, or the Landing's where none is open.
    pub fn access_in_view(&self) -> &RemoteAccess {
        self.access_on(self.open_origin())
    }

    /// Whether what is done to a Session on `origin` goes nowhere as things
    /// stand: its Remote does not answer, or does not let this side operate
    /// Sessions.
    pub fn acts_on_origin_are_refused(&self, origin: &Origin) -> bool {
        self.connection.is_unreachable(origin) || !self.access_on(origin).operates()
    }

    /// Refuses an act on a Session of `origin` where that is an Unreachable
    /// Remote or one that does not let this side operate Sessions, saying why
    /// on the composer line; answers whether it did.
    pub fn refuse_act_on(&mut self, origin: &Origin) -> bool {
        if self.refuse_origin_if_unreachable(origin).is_some() {
            return true;
        }
        let Some(why) = self.access_on(origin).why_not_operated() else {
            return false;
        };
        self.say(why);
        true
    }

    /// Refuses an act on the open Session as [`Self::refuse_act_on`] does one
    /// on any; answers whether it did.
    pub fn refuse_act_on_open_session(&mut self) -> bool {
        let Some(origin) = self.open.route().map(|session| session.origin.clone()) else {
            return false;
        };
        self.refuse_act_on(&origin)
    }

    /// Whether what the open Session waits on its reader for is shown and not
    /// to be answered from here.
    pub fn interventions_are_read_only(&self) -> bool {
        self.open
            .reference()
            .is_some_and(|session| !self.access_on(&session.origin).operates())
    }

    /// Whether no Intervention of the open Session can be answered: held out
    /// of sight, or only shown.
    pub fn interventions_are_out_of_reach(&self) -> bool {
        self.interventions_are_held() || self.interventions_are_read_only()
    }

    /// Why a Transcript in view is kept up to date no more, its Remote
    /// letting this side read its Sessions no longer.
    pub fn transcript_is_stale(&self) -> Option<String> {
        self.open.projection()?;
        self.access_in_view().why_stale()
    }

    /// What keeps this side from sending to the open Session, where it runs
    /// above this side's Posture Ceiling, and what brings it down.
    pub fn open_above_ceiling(&self) -> Option<AboveCeiling> {
        let access = self.access_in_view();
        if !access.operates() {
            return None;
        }
        access.above_ceiling(self.held_posture()?)
    }

    /// Why the open Session may not follow what its Server's Setting gives its
    /// Provider, where it may not: that is above this side's Posture Ceiling,
    /// or, not being known here, may be.
    pub fn why_open_session_may_not_follow_its_setting(&self) -> Option<String> {
        let session = &self.open.snapshot()?.session;
        let setting = session.agent_selection.as_ref().and_then(|selection| {
            self.model_picker.told_setting_posture(
                self.open_origin(),
                &selection.provider,
                session.approval_posture.as_ref(),
            )
        });
        self.access_in_view()
            .why_setting_not_allowed(setting.as_ref())
    }

    /// What to ask to bring the open Session down to this side's Posture
    /// Ceiling, where it is above it, and nothing is being asked of its
    /// posture already.
    pub fn lower_posture_request(
        &self,
    ) -> Option<(SessionReference, UpdateApprovalPostureRequest)> {
        let session = self.open.reference()?;
        if self
            .posture_in_flight
            .as_ref()
            .is_some_and(|(asked_of, _)| asked_of == session)
        {
            return None;
        }
        let lower = self.open_above_ceiling()?.lower?;
        Some((
            session.clone(),
            UpdateApprovalPostureRequest {
                posture: Some(lower.posture),
            },
        ))
    }

    /// The Approval Posture a Session begun from the Landing would run under,
    /// and how the Landing says it: the one chosen there, or what its
    /// Provider's Setting gives, held to this side's Posture Ceiling.
    pub fn landing_posture(&self) -> Option<LandingPosture> {
        let posture = self.landing_approval_posture().or_else(|| {
            self.landing_posture_provider()
                .filter(|provider| {
                    self.model_picker
                        .provider_has_approval_posture(&self.landing_origin, provider)
                })
                .and_then(|provider| self.landing_setting_posture(&provider))
        })?;
        Some(
            self.access_on(&self.landing_origin)
                .landing_posture(&posture),
        )
    }

    /// Why `id` is not allowed on the Server its work travels to, where it is
    /// not.
    pub fn why_command_not_allowed(&self, id: SemanticCommandId) -> Option<String> {
        let access = self.access_on(self.origin_acted_on(id)?);
        match needed_by(id)? {
            PeerCapability::SessionsOperate if id == SemanticCommandId::Watch => access
                .why_not_operated()
                .or_else(|| access.why_not_allowed(PeerCapability::ForgeRead)),
            PeerCapability::SessionsOperate => access.why_not_operated(),
            capability => access.why_not_allowed(capability),
        }
    }

    /// Notes what an event of `origin`'s catalog says of its Sessions being
    /// read: it may refuse them before this machine's Server has said it
    /// does, and reading them whole ends that.
    pub(crate) fn note_catalog_access(&mut self, origin: &Origin, event: &ManagedEvent) -> bool {
        match event {
            ManagedEvent::RemoteForbidden(_) => self.refused_catalogs.insert(origin.clone()),
            ManagedEvent::SessionCatalogReconciled(_) => self.refused_catalogs.remove(origin),
            _ => false,
        }
    }

    /// Takes this machine's Server's listing of its Remotes as saying what each
    /// allows: one whose Grant is another than `before` had, and now lets its
    /// Sessions be read, refuses them no longer, whatever it last answered.
    pub(crate) fn hear_grants(&mut self, before: &[Remote]) {
        let remotes = &self.remotes;
        self.refused_catalogs.retain(|origin| {
            let Some(now) = origin.remote_name().and_then(|name| remotes.named(name)) else {
                return false;
            };
            let moved = before
                .iter()
                .find(|was| was.fingerprint == now.fingerprint)
                .is_none_or(|was| was.grant() != now.grant());
            !(moved && now.allows(PeerCapability::SessionsRead))
        });
    }

    /// Hands what each Remote allows to the parts that keep to it.
    pub(crate) fn share_access(&mut self) {
        self.sidebar.know_access(self.access.clone());
        self.notifications.know_access(self.access.clone());
        self.model_picker.know_access(self.access.clone());
    }

    /// Takes that what some Remote allows may have moved: settles it, lets go
    /// of what may be read no longer, and asks again for what may be read
    /// again.
    pub(crate) fn settle_access(&mut self, now: Instant, applied: &mut Applied) {
        let settled = KnownAccess::refusing(self.remotes.listed(), &self.refused_catalogs);
        let moved = settled.moved_since(&self.access);
        self.access = settled;
        self.share_access();

        for remote in self.remotes.listed() {
            let origin = Origin::Remote(remote.name.clone());
            if let Some(chosen) = self.landing.approval_posture(&origin)
                && self
                    .access
                    .on(&origin)
                    .why_posture_not_allowed(&chosen)
                    .is_some()
            {
                self.landing.clear_approval_posture(&origin);
            }
        }
        self.sidebar.access_moved(&moved);
        let open = self.open.route().cloned();
        let setting = self.settings.notifications.events;
        applied
            .notifications
            .extend(
                self.notifications
                    .access_moved(&moved, open.as_ref(), setting, now),
            );
        if open.is_some_and(|open| moved.readable.contains(&open.origin))
            && let Some(route) = self.open.retry_failed(now + self.opening_loading_delay)
        {
            applied.reattach = Some(route);
        }
        applied.access_moved = moved;
    }
}

/// Whether acting on `id` changes a Session or what is kept of where one works,
/// so that a Server takes it only of a side it lets operate its Sessions: what
/// names its own subject, a row say, is refused by
/// [`ClientModel::refuse_act_on`] of that subject's Server.
pub const fn operates_sessions(id: SemanticCommandId) -> bool {
    matches!(needed_by(id), Some(PeerCapability::SessionsOperate))
}

/// What acting on `id` takes of the Server its work travels to, beyond
/// reading its Sessions. Every command is named, so that a new one says what
/// it takes.
const fn needed_by(id: SemanticCommandId) -> Option<PeerCapability> {
    use SemanticCommandId as Id;
    match id {
        Id::WorkspaceBrowse => Some(PeerCapability::FilesystemRead),
        Id::SessionNew
        | Id::SessionSidekick
        | Id::SessionSettle
        | Id::SessionUnsettle
        | Id::SessionRename
        | Id::SessionMove
        | Id::SessionDelete
        | Id::SessionCompact
        | Id::SessionIconChoose
        | Id::RenameDerive
        | Id::RenameSave
        | Id::SubagentStop
        | Id::WorktreeList
        | Id::WorktreeRemove
        | Id::WorktreeForceRemove
        | Id::WorkspaceIconChoose
        | Id::WorkspaceDescriptionEdit
        | Id::WorkspaceDescriptionSave
        | Id::QueuedPromptsOpen
        | Id::ModelList
        | Id::ModelOptions
        | Id::ModelOptionsApply
        | Id::ModelOptionReasoningCycle
        | Id::ApprovalPostureCycle
        | Id::ApprovalPostureOpen
        | Id::ApprovalPostureSelect
        | Id::ApprovalPostureLowerToCeiling
        | Id::ApprovalOpen
        | Id::ApprovalChoose
        | Id::ApprovalAccept
        | Id::ApprovalAcceptForSession
        | Id::ApprovalDecline
        | Id::ApprovalDeclineAndInterrupt
        | Id::QuestionnaireOpen
        | Id::QuestionnaireSubmit
        | Id::QuestionnaireDecline
        | Id::Watch
        | Id::PullRequestUnwatch
        | Id::GitActionsToggle
        | Id::GitCommit
        | Id::GitPush
        | Id::GitPullRequest
        | Id::GitCommitPush
        | Id::GitCommitPushPullRequest
        | Id::PullRequestCheckout
        | Id::LinkAdd => Some(PeerCapability::SessionsOperate),
        // What reads, moves about or is this machine's own. A picker choosing
        // for a Session or a Workspace is let go of, and not refused here, as
        // its Remote stops allowing the change.
        Id::ApprovalHide
        | Id::ApprovalChoicePrevious
        | Id::ApprovalChoiceNext
        | Id::ApprovalPosturePrevious
        | Id::ApprovalPostureNext
        | Id::ApprovalPostureClose
        | Id::QuestionnaireScrollUp
        | Id::QuestionnaireScrollDown
        | Id::QuestionnaireRequestPrevious
        | Id::QuestionnaireRequestNext
        | Id::QuestionnaireBack
        | Id::QuestionnaireNext
        | Id::QuestionnaireOmit
        | Id::QuestionnaireHide
        | Id::QuestionnaireChoicePrevious
        | Id::QuestionnaireChoiceNext
        | Id::QuestionnaireSelect
        | Id::QuestionnaireReview
        | Id::ApplicationExit
        | Id::CommandPaletteOpen
        | Id::ServerRestart
        | Id::ComposerPlaceCursor
        | Id::ComposerFocus
        | Id::ComposerClipboardPaste
        | Id::ComposerPasteExpand
        | Id::ComposerMenuPrevious
        | Id::ComposerMenuNext
        | Id::ComposerMenuSelect
        | Id::ComposerMenuClose
        | Id::PointerDrag
        | Id::HyperlinkOpen
        | Id::AttachmentOpen
        | Id::DiagramExpand
        | Id::DiagramSourceToggle
        | Id::DiagramCopySource
        | Id::DiagramCopyImage
        | Id::DiagramSaveSvg
        | Id::DiagramSavePng
        | Id::DiagramViewerZoomIn
        | Id::DiagramViewerZoomOut
        | Id::DiagramViewerFit
        | Id::DiagramViewerReset
        | Id::DiagramViewerClose
        | Id::VisualOpen
        | Id::VisualActivate
        | Id::VisualRestart
        | Id::VisualFocus
        | Id::VisualFocusRelease
        | Id::VisualCopyDescription
        | Id::VisualViewerClose
        | Id::VisualSaveHtml
        | Id::VisualViewSource
        | Id::VisualCopySource
        | Id::VisualCopyImage
        | Id::VisualSavePng
        | Id::TextSelectionCopy
        | Id::TextSelectionClear
        | Id::TextSelectionWord
        | Id::TextSelectionLine
        | Id::ThemeList
        | Id::ModelOptionsPrevious
        | Id::ModelOptionsNext
        | Id::ModelOptionsSelect
        | Id::ModelOptionsCancel
        | Id::SessionList
        | Id::SidekickOpen
        | Id::SessionContext
        | Id::ContextScrollUp
        | Id::ContextScrollDown
        | Id::ContextPageUp
        | Id::ContextPageDown
        | Id::ContextClose
        // The Usage Metrics view opens whatever is allowed, and says so itself.
        | Id::MetricsShow
        | Id::MetricsRefresh
        | Id::MetricsClose
        | Id::MetricsMachineNext
        | Id::MetricsRangeNext
        | Id::MetricsRangePrevious
        | Id::MetricsMeasureNext
        | Id::MetricsBreakdownNext
        | Id::MetricsModelViewToggle
        | Id::MetricsBucketPrevious
        | Id::MetricsBucketNext
        | Id::MetricsBucketFirst
        | Id::MetricsBucketLast
        | Id::MetricsBucketClear
        | Id::MetricsFocusPrevious
        | Id::MetricsFocusNext
        | Id::MetricsFocusClear
        | Id::MetricsTabNext
        | Id::MetricsTabPrevious
        | Id::MetricsPanelFocusNext
        | Id::MetricsPanelFocusPrevious
        | Id::MetricsPanelFocusClear
        | Id::MetricsPanelItemClear
        | Id::MetricsPanelItemPrevious
        | Id::MetricsPanelItemNext
        | Id::MetricsPanelItemUp
        | Id::MetricsPanelItemDown
        | Id::MetricsToolsSortToggle
        | Id::MetricsInsightsPageUp
        | Id::MetricsInsightsPageDown
        | Id::MetricsInsightsScrollUp
        | Id::MetricsInsightsScrollDown
        | Id::RemoteIconChoose
        | Id::RenameInsert
        | Id::RenameDeleteBackward
        | Id::RenameClear
        | Id::RenameCancel
        | Id::IconPickerLeft
        | Id::IconPickerRight
        | Id::IconPickerUp
        | Id::IconPickerDown
        | Id::IconPickerChoose
        | Id::IconPickerClose
        | Id::IconPickerSearchInsert
        | Id::IconPickerSearchDelete
        | Id::WorkspaceDescriptionInsert
        | Id::WorkspaceDescriptionDeleteBackward
        | Id::WorkspaceDescriptionClear
        | Id::WorkspaceDescriptionCancel
        | Id::WorkspacePickerMenuPrevious
        | Id::WorkspacePickerMenuNext
        | Id::WorkspacePickerMenuSelect
        | Id::WorkspacePickerMenuClose
        | Id::RemoteAccessOpen
        | Id::PeersOpen
        | Id::ConnectOpen
        | Id::PairOpen
        | Id::ConnectReviewBack
        | Id::ConnectConfirm
        | Id::ConnectFocusNext
        | Id::ConnectPrevious
        | Id::ConnectNext
        | Id::LandingMove
        | Id::ConnectRestoreOrder
        | Id::ConnectMoveAddressUp
        | Id::ConnectMoveAddressDown
        | Id::ConnectPairAnother
        | Id::ConnectLookAgain
        | Id::ConnectPasteSelected
        | Id::ConnectEditRemote
        | Id::RemoteEditInsert
        | Id::RemoteEditDelete
        | Id::RemoteEditPreviousIcon
        | Id::RemoteEditNextIcon
        | Id::RemoteEditSave
        | Id::RemoteEditCancel
        | Id::ConnectRemoveRemote
        | Id::ConnectPairBackAct
        | Id::ConnectPairBackAddRelay
        | Id::ConnectAcceptOffer
        | Id::ConnectToggleOfferSharing
        | Id::ConnectCheckOffer
        | Id::ConnectDeclineOffer
        | Id::ConnectWithdrawOffer
        | Id::ConnectScrollUp
        | Id::ConnectScrollDown
        | Id::ConnectPageUp
        | Id::ConnectPageDown
        | Id::ConnectClose
        | Id::InviteComputer
        | Id::ServeOpen
        | Id::ServeTurnOff
        | Id::ServeRetry
        | Id::ServeInvitePhone
        | Id::ServeIssueInvite
        | Id::ServeInviteGrant
        | Id::ServeEditPeer
        | Id::ServeGrantPreviousChoice
        | Id::ServeGrantNextChoice
        | Id::ServeGrantSave
        | Id::ServeGrantCancel
        | Id::ServePrevious
        | Id::ServeNext
        | Id::ServeNetworkDetails
        | Id::ServeToggleAddress
        | Id::ServeConfirm
        | Id::ServeRevealInvite
        | Id::ServeCopyInvite
        | Id::ServeEndInvite
        | Id::ServeRemovePeer
        | Id::ServeRemoveEveryPeer
        | Id::ServeShowQrCode
        | Id::ServeHideQrCode
        | Id::ServeInteractivePair
        | Id::ConnectInteractivePair
        | Id::VerifyInteractiveCode
        | Id::EndInteractivePair
        | Id::ServeInteractiveReplace
        | Id::ServeRelayLogin
        | Id::ServeRelayServeThrough
        | Id::ServeRelayAdd
        | Id::ServeEditAddress
        | Id::ServeShareHostname
        | Id::ServeAddHostname
        | Id::ServeAddManualIp
        | Id::ServeDirectExtraInsert
        | Id::ServeDirectExtraBackspace
        | Id::ServeDirectExtraConfirm
        | Id::ServeDirectExtraCancel
        | Id::ServeMoveToHardware
        | Id::ServeDismissIdentityNotice
        | Id::ServeCreateIdentity
        | Id::ServeToggleFingerprint
        | Id::ServeCopyFingerprint
        | Id::ServeCopyPeerRedactedHistory
        | Id::ServeTogglePeerDetails
        | Id::ServeRegenerateInvite
        | Id::ConnectToggleRemoteDetails
        | Id::ConnectCheckConnectivity
        | Id::ConnectCopyFingerprint
        | Id::ConnectCopyRedactedHistory
        | Id::IdentityStepPrevious
        | Id::IdentityStepNext
        | Id::IdentityStepConfirm
        | Id::IdentityStepTurnOffServing
        | Id::IdentityStepRetry
        | Id::IdentityStepCancel
        | Id::ServeClose
        | Id::IdentityModalSwitch
        | Id::IdentityModalChoose
        | Id::IdentityModalCancel
        | Id::RelayOpen
        | Id::RelayPrevious
        | Id::RelayNext
        | Id::RelayAdd
        | Id::RelayAddressInsert
        | Id::RelayAddressDeleteBackward
        | Id::RelayLogin
        | Id::RelayCopyAddress
        | Id::RelayOpenBrowser
        | Id::RelayAddLogin
        | Id::RelayCopyCode
        | Id::RelayRemove
        | Id::RelayServeThroughToggle
        | Id::RelayClose
        | Id::OnboardingOpen
        | Id::OnboardingProvidersPrevious
        | Id::OnboardingProvidersNext
        | Id::OnboardingProvidersToggle
        | Id::OnboardingProvidersRecheck
        | Id::OnboardingIconsPrevious
        | Id::OnboardingIconsNext
        | Id::OnboardingNext
        | Id::OnboardingBack
        | Id::OnboardingLeave
        | Id::OnboardingDerivationPrevious
        | Id::OnboardingDerivationNext
        | Id::OnboardingDerivationPageUp
        | Id::OnboardingDerivationPageDown
        | Id::OnboardingRootsPrevious
        | Id::OnboardingRootsNext
        | Id::OnboardingRootsInsert
        | Id::OnboardingRootsDeleteBackward
        | Id::OnboardingRootsRemove
        | Id::OnboardingRootsBrowse
        | Id::SidebarToggle
        | Id::SidebarWiden
        | Id::SidebarNarrow
        | Id::SidebarWidthReset
        | Id::SidebarPrevious
        | Id::SidebarNext
        | Id::SidebarAttach
        | Id::SidebarLeave
        | Id::SidebarFocus
        | Id::SidebarScopeChoose
        | Id::SidebarMenuPrevious
        | Id::SidebarMenuNext
        | Id::SidebarMenuSelect
        | Id::SidebarMenuClose
        | Id::AsideToggle
        | Id::AsideWiden
        | Id::AsideNarrow
        | Id::AsideWidthReset
        | Id::AsideLeave
        | Id::AsidePrevious
        | Id::AsideNext
        | Id::AsideOpen
        | Id::RemoteRetry
        | Id::SettingsOpen
        | Id::UpdateOpen
        | Id::WslOpen
        | Id::UpdateCheck
        | Id::UpdateClose
        | Id::UpdateActionPrevious
        | Id::UpdateActionNext
        | Id::UpdateActionRun
        | Id::UpdateNotesPageUp
        | Id::UpdateNotesPageDown
        | Id::UpdateSnooze
        | Id::UpdateStage
        | Id::UpdateApplyConfirm
        | Id::UpdateApply
        | Id::UpdateApplyCancel
        | Id::UpdateCopyCommand
        | Id::UpdateCopyReleaseUrl
        | Id::SettingsPrevious
        | Id::SettingsNext
        | Id::SettingsTabPrevious
        | Id::SettingsTabNext
        | Id::SettingsRowOpen
        | Id::SettingsProviderLeave
        | Id::SettingsProviderToggle
        | Id::SettingsProvidersRecheck
        | Id::SettingsProvidersCheckUpdates
        | Id::SettingsProviderUpdate
        | Id::SettingsProviderUpdateCancel
        | Id::SettingsValueCycle
        | Id::SettingsValuePrevious
        | Id::SettingsValueNext
        | Id::SettingsReset
        | Id::SettingsRowDetailsToggle
        | Id::SettingsRowKeyCopy
        | Id::SettingsClose
        | Id::SettingsNumericDeleteBackward
        | Id::SettingsNumericApply
        | Id::SettingsNumericCancel
        | Id::SettingsListPrevious
        | Id::SettingsListNext
        | Id::SettingsListInsert
        | Id::SettingsListDeleteBackward
        | Id::SettingsListRemove
        | Id::SettingsListBrowse
        | Id::SettingsListSave
        | Id::SettingsListCancel
        | Id::SettingsProvidersBrowseRegistry
        | Id::SettingsProvidersAddManual
        | Id::SettingsIntegrationsOpen
        | Id::LandingPullRequestDetach
        | Id::LinksToggle
        | Id::WatchesOpen
        | Id::SettingsTextInsert
        | Id::SettingsTextDeleteBackward
        | Id::SettingsTextDeleteForward
        | Id::SettingsTextLeft
        | Id::SettingsTextRight
        | Id::SettingsTextUp
        | Id::SettingsTextDown
        | Id::SettingsTextLineStart
        | Id::SettingsTextLineEnd
        | Id::SettingsTextSave
        | Id::SettingsTextCancel
        | Id::IssuesToggle
        | Id::NetworkMapToggle
        | Id::NetworkMapBack
        | Id::NetworkMapForward
        | Id::NetworkMapSearch
        | Id::NetworkMapZoomIn
        | Id::NetworkMapZoomOut
        | Id::NetworkMapFitAll
        | Id::NetworkMapResetLayout
        | Id::NetworkMapCentre
        | Id::NetworkMapFocusSelection
        | Id::NetworkMapShowGraph
        | Id::NetworkMapShowList
        | Id::LandingIssueDetach
        | Id::RegistryBrowserPrevious
        | Id::RegistryBrowserNext
        | Id::RegistryBrowserSearchInsert
        | Id::RegistryBrowserSearchDeleteBackward
        | Id::RegistryBrowserChannelCycle
        | Id::RegistryBrowserRefresh
        | Id::RegistryBrowserInstall
        | Id::RegistryBrowserClose
        | Id::RegistryBrowserInstallCancel
        | Id::RegistryBrowserChannelChoose
        | Id::ManualFormPrevious
        | Id::ManualFormNext
        | Id::ManualFormInsert
        | Id::ManualFormDeleteBackward
        | Id::ManualFormRemoveRow
        | Id::ManualFormRevealToggle
        | Id::ManualFormEnter
        | Id::ManualFormSave
        | Id::ManualFormCancel
        | Id::OnboardingProvidersBrowseRegistry
        | Id::SubagentBrowse
        | Id::SubagentOpen
        | Id::SubagentLeave
        | Id::TranscriptFoldsToggle
        | Id::TranscriptGroupsToggle
        | Id::TranscriptTurnToggle
        | Id::TranscriptTurnsToggle
        | Id::TranscriptFocus
        | Id::WorkspaceList
        | Id::DirectoryBrowserPrevious
        | Id::DirectoryBrowserNext
        | Id::DirectoryBrowserRowToggle
        | Id::DirectoryBrowserRowEnter
        | Id::DirectoryBrowserRowParent
        | Id::DirectoryBrowserPathInsert
        | Id::DirectoryBrowserPathDeleteBackward
        | Id::DirectoryBrowserPathComplete
        | Id::DirectoryBrowserChoose
        | Id::DirectoryBrowserClose
        | Id::DirectoryBrowserHiddenToggle
        | Id::WorktreePrevious
        | Id::WorktreeNext
        | Id::WorktreeSelect
        | Id::WorktreeClose
        | Id::PointerClick { .. }
        | Id::MetricsMachineSelect
        | Id::MetricsRangeSelect(_)
        | Id::MetricsMeasureSelect(_)
        | Id::MetricsBreakdownSelect(_)
        | Id::MetricsModelViewSelect(_)
        | Id::MetricsBucketSelect { .. }
        | Id::MetricsSeriesToggle { .. }
        | Id::MetricsSeriesSolo { .. }
        | Id::MetricsSessionOpen { .. }
        | Id::MetricsTabSelect(_)
        | Id::MetricsPanelFocus(_)
        | Id::MetricsPanelItemSelect { .. }
        | Id::MetricsPanelItemOpen { .. }
        | Id::MetricsPanelScrollUp { .. }
        | Id::MetricsPanelScrollDown { .. }
        | Id::SidebarWidthSet { .. }
        | Id::AsideWidthSet { .. }
        | Id::SettingsNumericInsert(_) => None,
    }
}
