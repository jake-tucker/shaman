//! What the runtime hands a Client: what a Server's streams said, and what
//! each thing asked of a Server came to.

use shaman_client_model::{
    agent_selection::NewSessionAgentRequest,
    attachments::{AttachmentCheckId, ClipboardRead, PasteId, ThumbnailRequest},
    context::ContextBreakdownRefusal,
    directory_browser::DirectoryListingId,
    events::{ManagedEvent, SessionEvent, SubagentTreeEvent},
    file_diffs::FileChangeDiffFailure,
    forge_media::{ForgeMediaBytes, ForgeMediaFailure, ForgeMediaRequest},
    listing::SessionListRequest,
    metrics::MetricsReadRefusal,
    model_picker::ModelListRequest,
    session::AttachFailure,
    submission::{CreationAttempt, PreparationAttempt, PreparationFailure},
    visuals::{
        VisualDocumentBundle, VisualDocumentFailure, VisualDocumentRequest, VisualExportBytes,
        VisualExportFailure, VisualExportRequest, VisualStillBytes, VisualStillFailure,
        VisualStillRequest,
    },
    workspaces::{WorkspaceListRequest, WorkspaceResolutionSurface},
    worktree_picker::CheckoutRemovalId,
};
use shaman_protocol::{
    ActivityId, AgentSelection, AgentSelectionOperationId, ApprovalId, AttachmentDescriptor,
    AttachmentId, ContextBreakdown, DirectoryListing, FileChangeDiffs, InsightsReport,
    ModelCatalog, MoveOutcome, NewSessionAgent, Origin, PrepareCheckoutResult, PromptId,
    QuestionnaireId, RemoveCheckoutResult, ResolvedWorkspace, SessionErrorCode, SessionListItem,
    SessionReference, SessionSnapshot, SettingsSnapshot, SkillCatalog, SkillCatalogRequest,
    UsageMetricsReport, WorkspaceId, WorkspaceListing,
};

use crate::Client;

/// An event as the runtime hands it out: with the ticket the reply that
/// answers it names, and, where it answers something awaited, how many
/// replies the runtime had carried out when it judged it still awaited.
pub struct Handed<C: Client> {
    pub ticket: crate::Ticket,
    pub event: Event<C>,
    pub(crate) judged_after: Option<u64>,
}

impl<C: Client> Handed<C> {
    pub(crate) fn new(ticket: crate::Ticket, event: Event<C>, judged_after: Option<u64>) -> Self {
        Self {
            ticket,
            event,
            judged_after,
        }
    }

    /// `event` as the runtime would hand it out as the `handed`th event,
    /// judged awaited by nothing, for a test that feeds a Client's model
    /// what a runtime would with no runtime running: the model takes it
    /// whatever it has replied.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(handed: u64, event: Event<C>) -> Self {
        Self::new(crate::Ticket(handed), event, None)
    }
}

/// One event the runtime hands its Client.
#[allow(
    clippy::large_enum_variant,
    reason = "nearly every event is the runtime's own, so boxing it would cost an allocation each"
)]
pub enum Event<C: Client> {
    /// What a Server said, or what something the runtime carried out came to.
    Runtime(RuntimeEvent),
    /// What a thumbnail fetch [`crate::Ask::Thumbnail`] asked for came to:
    /// what the Client turned the Attachment's bytes into, at what it asked,
    /// or `None` where the fetch or the turning failed.
    Thumbnail {
        request: ThumbnailRequest,
        attachment_id: AttachmentId,
        at: C::DrawnAt,
        drawable: Option<C::Drawable>,
    },
    /// An answer to one of the Client's own requests.
    Own(C::Answer),
}

impl<C: Client> std::fmt::Debug for Event<C>
where
    C::Answer: std::fmt::Debug,
    C::DrawnAt: std::fmt::Debug,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Runtime(event) => formatter.debug_tuple("Runtime").field(event).finish(),
            Self::Thumbnail {
                request,
                attachment_id,
                at,
                drawable,
            } => formatter
                .debug_struct("Thumbnail")
                .field("request", request)
                .field("attachment_id", attachment_id)
                .field("at", at)
                .field("made", &drawable.is_some())
                .finish(),
            Self::Own(answer) => formatter.debug_tuple("Own").field(answer).finish(),
        }
    }
}

/// What a Server said, or what something the runtime carried out came to.
#[derive(Debug)]
pub enum RuntimeEvent {
    /// An event of the Client's own Server's lifecycle stream.
    Lifecycle(ManagedEvent),
    /// An event of `origin`'s catalog stream.
    Catalog {
        origin: Origin,
        event: ManagedEvent,
    },
    /// The open Session's stream failed for good, saying why as `origin`'s
    /// catalog would: the Remote serving it failed for good, or the Session
    /// was deleted. It lands as the catalog's news would, the catalog being
    /// behind it or never bringing it.
    SessionStreamFailed {
        origin: Origin,
        event: ManagedEvent,
    },
    /// An event of the open Session's stream.
    Session(SessionEvent),
    /// The open Session's stream dropped, and is to be subscribed to again
    /// where the Client still has it open ([`crate::RuntimeRequest::Subscribe`]).
    SessionStreamEnded,
    /// An event of the per-tree subscription asked through `through`.
    SubagentTree {
        through: SessionReference,
        event: SubagentTreeEvent,
    },
    PromptAdmitted {
        session: SessionReference,
        prompt_id: PromptId,
    },
    PromptAdmissionFailed {
        session: SessionReference,
        prompt_id: PromptId,
        error: String,
    },
    /// The Session a creation this Client asked for made. Its stream is
    /// subscribed to where the Client, having taken it, has it open.
    SessionCreated(Box<SessionSnapshot>),
    SessionCreationFailed {
        attempt: CreationAttempt,
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    },
    CheckoutPrepared {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        result: Box<PrepareCheckoutResult>,
    },
    /// The preparation `attempt` for `prompt_id` failed outright, as
    /// `failure` says why.
    CheckoutPreparationFailed {
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        failure: PreparationFailure,
    },
    /// The Session an attach asked for, as its Server answered, while that
    /// attach is still the one awaited. Its stream is adopted where the
    /// Client, having taken it, has it open.
    SessionAttached {
        reference: SessionReference,
        snapshot: Box<SessionSnapshot>,
    },
    /// The attach asked for failed, as `failure` says why.
    SessionAttachFailed {
        reference: SessionReference,
        failure: AttachFailure,
    },
    SessionsListed {
        request: SessionListRequest,
        sessions: Vec<SessionListItem>,
    },
    SessionListingFailed {
        request: SessionListRequest,
        error: String,
    },
    WorkspacesListed {
        request: WorkspaceListRequest,
        listing: WorkspaceListing,
    },
    WorkspaceListingFailed {
        request: WorkspaceListRequest,
        error: String,
    },
    SkillsListed {
        request: SkillCatalogRequest,
        catalog: SkillCatalog,
    },
    SkillListingFailed {
        request: SkillCatalogRequest,
        error: String,
    },
    WorkspaceResolved {
        origin: Origin,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        result: Result<ResolvedWorkspace, String>,
    },
    /// The Client's own Server could not remember what was chosen on the
    /// Landing, and why.
    LandingChoiceNotRemembered(String),
    /// What the Landing's Server gives a Session naming no Agent, as it
    /// answered `request`, or `None` where it could not be read.
    NewSessionAgentRead {
        request: NewSessionAgentRequest,
        said: Option<NewSessionAgent>,
    },
    AgentSelectionUpdated {
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    },
    AgentSelectionUpdateFailed {
        operation_id: AgentSelectionOperationId,
        error: String,
    },
    SessionMoved {
        session: SessionReference,
        outcome: Box<MoveOutcome>,
    },
    SessionMoveFailed {
        session: SessionReference,
        error: String,
    },
    /// `session` was settled as this Client asked.
    SessionSettled {
        session: SessionReference,
    },
    /// Cancelling `prompt_id` in `session` failed.
    PromptCancelFailed {
        session: SessionReference,
        prompt_id: PromptId,
        error: String,
    },
    /// An operation asked of the Session open as `asked_from` failed.
    SessionOperationFailed {
        asked_from: Option<SessionReference>,
        error: String,
    },
    ClipboardRead {
        paste: PasteId,
        read: ClipboardRead,
    },
    AttachmentUploaded {
        paste: PasteId,
        descriptor: AttachmentDescriptor,
    },
    AttachmentUploadFailed {
        paste: PasteId,
        reason: String,
    },
    AttachmentsChecked {
        check: AttachmentCheckId,
        result: Result<Vec<AttachmentId>, String>,
    },
    ContextBreakdownRead {
        request_id: uuid::Uuid,
        result: Result<ContextBreakdown, ContextBreakdownRefusal>,
    },
    FileChangeDiffsRead {
        session: SessionReference,
        activity_id: ActivityId,
        revision: u32,
        result: Result<FileChangeDiffs, FileChangeDiffFailure>,
    },
    /// What submitting a Decision for Approval `id` in `session` came to, with
    /// the authoritative Session snapshot read afterward where available.
    ApprovalSubmissionReconciled {
        session: SessionReference,
        id: ApprovalId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
    },
    /// What submitting an Answer or Decline for Questionnaire `id` in `session`
    /// came to, with the authoritative Session snapshot read afterward where
    /// available.
    QuestionnaireSubmissionReconciled {
        session: SessionReference,
        id: QuestionnaireId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
    },
    /// What one of the model's asks of this machine's updater came to.
    Update(shaman_client_model::update::UpdateAnswer),
    /// What one of the model's asks of this machine's WSL2 administration
    /// routes came to.
    Wsl(shaman_client_model::wsl::WslAnswer),
    RemoteEdit(shaman_client_model::remote_edit::Answer),
    Interactive(uuid::Uuid, shaman_client_model::interactive::Update),
    Discovery(
        shaman_client_model::discovery::ConnectRequest,
        shaman_client_model::discovery::Answer,
    ),
    RelayEntries(shaman_client_model::relays::Answer),
    PairingFinished(
        Option<uuid::Uuid>,
        uuid::Uuid,
        Box<Result<shaman_protocol::InviteCompletion, shaman_protocol::SessionError>>,
    ),
    InviteVerification(shaman_client_model::invite::VerificationAnswer),
    Identity(shaman_client_model::identity_step::IdentityAnswer),
    /// What one of the model's asks of a Forge came to.
    Forge(shaman_client_model::integrations::ForgeAnswer),
    /// What fetching a Forge's image came to: its bytes, or why its Server
    /// passed none on.
    ForgeMediaFetched {
        request: ForgeMediaRequest,
        result: Result<ForgeMediaBytes, ForgeMediaFailure>,
    },
    /// What fetching a published visual's still preview came to: its bytes, or
    /// why it could not be read.
    VisualStillFetched {
        request: VisualStillRequest,
        result: Result<VisualStillBytes, VisualStillFailure>,
    },
    /// What fetching a published visual's immutable HTML document and captured
    /// assets came to: the self-contained bundle, or why it could not be read.
    VisualDocumentFetched {
        request: VisualDocumentRequest,
        result: Result<VisualDocumentBundle, VisualDocumentFailure>,
    },
    /// What fetching a published visual's standalone HTML export came to: its
    /// standalone HTML bytes, or why it could not be read.
    VisualExportFetched {
        request: VisualExportRequest,
        result: Result<VisualExportBytes, VisualExportFailure>,
    },
    /// What one of the Issues browser's asks came to.
    Issues(Box<shaman_client_model::issues::IssuesAnswer>),
    /// How the pull requests one ask named stand.
    PullRequestStatuses(Box<shaman_client_model::pull_request_statuses::PullRequestStatusesAnswer>),
    /// What one of the asks of the work on pull requests came to, or one more
    /// thing heard of a git action it follows.
    Work(Box<shaman_client_model::pull_request_work::WorkAnswer>),
    UsageMetricsRead {
        request_id: uuid::Uuid,
        result: Result<Box<UsageMetricsReport>, MetricsReadRefusal>,
    },
    InsightsRead {
        request_id: uuid::Uuid,
        result: Result<Box<InsightsReport>, MetricsReadRefusal>,
    },
    /// One Remote Origin's loss has outlived the 1-second silent window and
    /// shows subdued `"Reconnecting"`.
    ReconnectingElapsed(Origin),
    /// One Origin's loss has outlived its grace (3 s for Remotes, 1 s for
    /// Local).
    GraceElapsed(Origin),
    /// An opening Session still loading is to say so.
    OpeningLoadingDelayElapsed,
    /// The Subagent tree still arriving is to say so.
    TreeLoadingDelayElapsed,
    /// A held outcome Notification's hold window has elapsed.
    NotificationHoldElapsed,
    /// A period of what moves of its own accord has passed.
    Tick,
    /// What a Server listed of a directory the Directory Browser opened.
    DirectoryListed {
        listing_id: DirectoryListingId,
        result: Result<DirectoryListing, String>,
    },
    /// A Workspace's Description landed on its Server.
    WorkspaceDescriptionSaved {
        origin: Origin,
        workspace_id: WorkspaceId,
    },
    /// A Workspace's Description did not land on its Server.
    WorkspaceDescriptionSetFailed {
        origin: Origin,
        workspace_id: WorkspaceId,
        error: String,
    },
    /// What a Server answered for a Worktree removal preview or removal.
    CheckoutRemoval {
        request_id: CheckoutRemovalId,
        result: Result<Box<RemoveCheckoutResult>, String>,
    },
    /// Initial cached Model Catalog listing answered for `request`.
    ModelsListed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    /// Fresh Model Catalog answered for `request`, completing it.
    ModelsRefreshed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    /// Model Catalog listing or refresh failed for `request`.
    ModelListingFailed {
        request: ModelListRequest,
        error: String,
    },
    /// The Server accepted an Approval Posture update for `session`.
    ApprovalPostureUpdated {
        session: SessionReference,
    },
    /// The Server refused or failed an Approval Posture update for `session`.
    ApprovalPostureUpdateFailed {
        session: SessionReference,
        error: String,
    },
    /// This Client's own Server saved a Setting change and returned the
    /// effective Settings now in force.
    SettingMutated {
        request_id: u64,
        snapshot: Box<SettingsSnapshot>,
    },
    /// This Client's own Server refused or could not answer a Setting change.
    SettingMutationFailed {
        request_id: u64,
        error: String,
    },
    /// Whether `opening_id`'s Session Origin offers derived Title proposals.
    TitleProposalOffered {
        opening_id: u64,
        offered: bool,
    },
    /// The result of a Title derivation request.
    TitleProposed {
        request_id: u64,
        result: Result<String, String>,
    },
    /// The Server saved the Title for `session`.
    SessionTitleSaved {
        session: SessionReference,
    },
    /// The Server refused or failed saving the Title for `session`.
    SessionTitleSetFailed {
        session: SessionReference,
        error: String,
    },
    /// The Server deleted `session`.
    SessionDeleted {
        session: SessionReference,
    },
    /// The Server refused or failed deleting `session`.
    SessionDeletionFailed {
        session: SessionReference,
        code: Option<SessionErrorCode>,
        error: String,
    },
    /// The Server updated `session`'s Icon.
    SessionIconSet {
        session: SessionReference,
    },
    /// The Server refused or failed updating `session`'s Icon.
    SessionIconSetFailed {
        session: SessionReference,
        error: String,
    },
    /// The Server updated `workspace_id`'s Icon on `origin`.
    WorkspaceIconSet {
        origin: Origin,
        workspace_id: WorkspaceId,
    },
    /// The Server refused or failed updating `workspace_id`'s Icon on `origin`.
    WorkspaceIconSetFailed {
        origin: Origin,
        workspace_id: WorkspaceId,
        error: String,
    },
}
