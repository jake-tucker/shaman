//! What a Client hands the runtime: what to carry out, where the Client
//! stands as it asks, and what it wants kept.

use std::{
    collections::{BTreeSet, HashSet},
    path::PathBuf,
    time::Instant,
};

use shaman_client_model::{
    agent_selection::NewSessionAgentRequest,
    attachments::{AttachmentCheckId, PasteId, ThumbnailRequest},
    directory_browser::DirectoryListingId,
    entrance::ClientTransition,
    forge_media::{ForgeMedia, ForgeMediaRequest},
    listing::SessionListRequest,
    model_picker::ModelListRequest,
    visuals::{VisualDocumentRequest, VisualExportRequest, VisualStillRequest},
    workspaces::{WorkspaceListRequest, WorkspaceResolutionSurface},
    worktree_picker::CheckoutRemovalId,
};
use shaman_protocol::{
    ActivityId, ApprovalPosture, AttachmentId, CheckoutRemovalTarget, InsightsQuery,
    ListDirectoryRequest, Origin, RecentWorkspaceRequest, RemoveCheckoutRequest,
    ResolveWorkspaceRequest, SessionReference, SettingMutation, SkillCatalogRequest,
    UpdateApprovalPostureRequest, UsageMetricsQuery, VisualId, WorkspaceId,
};

use crate::Client;

/// What a Client hands back, in the order its model made them: for an
/// event, which it names by the [`Ticket`] the event was handed out with, or
/// for something its reader did, which names none. Each says where the
/// Client stands now, what to carry out, in order, and what it wants kept
/// once that is carried out, where it says.
///
/// Every event the runtime hands out is answered by the reply naming its
/// ticket, and only that reply settles what the event left: an attach
/// answered or a Session created is adopted by the Session that reply says
/// is open. A reply the reader's act made in the meantime settles nothing,
/// whatever it says is open.
pub struct Reply<C: Client> {
    /// The event this reply answers, or `None` for a reader's act.
    pub answers: Option<Ticket>,
    /// The event answered, handed back where the Client's model refused it,
    /// having replied since the runtime judged it still awaited
    /// ([`Replier::takes`]).
    pub(crate) refused: Option<crate::Event<C>>,
    pub whereabouts: Whereabouts,
    pub asks: Vec<Ask<C>>,
    /// What to keep as things now stand, for a Client that has settled: the
    /// TUI says so once it has drawn.
    pub wants: Option<Wants>,
}

impl<C: Client> Reply<C> {
    /// What the reader's act asks, the Client's whereabouts as `whereabouts` says.
    pub fn asking(whereabouts: Whereabouts, asks: impl IntoIterator<Item = Ask<C>>) -> Self {
        Self {
            answers: None,
            refused: None,
            whereabouts,
            asks: asks.into_iter().collect(),
            wants: None,
        }
    }

    /// The answer to the event handed out with `ticket`.
    pub fn answering(
        ticket: Ticket,
        whereabouts: Whereabouts,
        asks: impl IntoIterator<Item = Ask<C>>,
    ) -> Self {
        Self {
            answers: Some(ticket),
            ..Self::asking(whereabouts, asks)
        }
    }

    /// The refusal of `handed`, which the Client's model may not take as it
    /// stands, having replied since the runtime judged it
    /// ([`Replier::takes`]): the runtime judges it again once those replies
    /// are carried out, and hands it out again only where it is still
    /// awaited.
    pub fn refusing(handed: crate::Handed<C>, whereabouts: Whereabouts) -> Self {
        Self {
            answers: Some(handed.ticket),
            refused: Some(handed.event),
            ..Self::asking(whereabouts, [])
        }
    }

    /// This reply, wanting `wants` kept once it is carried out.
    pub fn wanting(mut self, wants: Wants) -> Self {
        self.wants = Some(wants);
        self
    }
}

/// Which event the runtime handed out, which the reply answering it names.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Ticket(pub(crate) u64);

/// The two ends of the one route a Client's replies take back to
/// [`crate::Runtime::run`]: the [`Replier`] the Client's model sends every
/// reply it makes through, and the [`Replies`] the runtime reads them from,
/// in the order the model made them.
pub fn replies<C: Client>() -> (Replier<C>, Replies<C>) {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    (
        Replier {
            sender,
            made: 0,
            last: None,
        },
        Replies(receiver),
    )
}

/// Whether a reply moves what the runtime judges an answer still awaited
/// by: it asks something, or says the Client is elsewhere than the reply
/// before it said. A reply that only says what the Client wants kept, or
/// refuses an event, is not counted. Both ends count the replies that do the
/// same way, the [`Replier`] as each is made and the runtime as each is
/// carried out. An uncounted reply answering an event may still settle what
/// that event left, which is sound only because [`crate::Runtime::run`]
/// hands nothing else out while that event is unanswered.
pub(crate) fn moves_judgments<C: Client>(
    before: Option<&Whereabouts>,
    whereabouts: &Whereabouts,
    asks: &[Ask<C>],
) -> bool {
    !asks.is_empty() || before != Some(whereabouts)
}

/// Where a Client's model sends every reply it makes, counting them. There
/// is one for a model, and none other: what the runtime hands out of the
/// answers it awaits is judged against the replies it has carried out, and
/// only this count tells the model whether that judgment is still true.
pub struct Replier<C: Client> {
    sender: tokio::sync::mpsc::UnboundedSender<Reply<C>>,
    /// How many replies it has made that move what answers are judged by.
    made: u64,
    /// Where the reply made last said the Client is.
    last: Option<Whereabouts>,
}

impl<C: Client> Replier<C> {
    /// Sends a reply the model made, answering whether the runtime is still
    /// there to carry it out.
    pub fn send(&mut self, reply: Reply<C>) -> bool {
        if moves_judgments(self.last.as_ref(), &reply.whereabouts, &reply.asks) {
            self.made = self.made.wrapping_add(1);
        }
        self.last = Some(reply.whereabouts.clone());
        self.sender.send(reply).is_ok()
    }

    /// Whether the model may take `handed` as it now stands: it may, unless the
    /// runtime judged the answer still awaited before carrying out a reply the
    /// model has made since that asks something or says the Client is elsewhere
    /// — the reader having moved the Landing, left the Session or opened
    /// another meanwhile. Where it may not, the model answers it with
    /// [`Reply::refusing`], and sends nothing on that account.
    pub fn takes(&self, handed: &crate::Handed<C>) -> bool {
        handed
            .judged_after
            .is_none_or(|carried| carried == self.made)
    }

    /// Takes `handed` where the model may, answering its ticket and event
    /// for the model to apply and answer with [`Reply::answering`]; where it
    /// may not, sends its refusal, the Client being where `whereabouts`
    /// says, and answers `None`. This keeps the contract without the Client
    /// having to: nothing is taken that [`Self::takes`] would not allow.
    pub fn take(
        &mut self,
        handed: crate::Handed<C>,
        whereabouts: Whereabouts,
    ) -> Option<(Ticket, crate::Event<C>)> {
        if self.takes(&handed) {
            return Some((handed.ticket, handed.event));
        }
        self.send(Reply::refusing(handed, whereabouts));
        None
    }
}

/// What [`crate::Runtime::run`] reads a Client's replies from, in the order
/// its model made them.
pub struct Replies<C: Client>(tokio::sync::mpsc::UnboundedReceiver<Reply<C>>);

impl<C: Client> Replies<C> {
    pub(crate) async fn next(&mut self) -> Option<Reply<C>> {
        self.0.recv().await
    }

    /// A reply already made, if any, for a test that carries replies out at
    /// moments of its own choosing, or reads what a Client's model replied
    /// with no runtime running at all.
    #[cfg(any(test, feature = "test-support"))]
    pub fn ready(&mut self) -> Option<Reply<C>> {
        self.0.try_recv().ok()
    }

    /// Whether no reply is waiting, for the same test.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Where a Client is — the Server its Landing stands on and the Session it
/// has open, which may live on another — which the runtime judges a Server's
/// answers by: an answer to what the Landing asked is dropped where the
/// Landing has moved to another Server since, and a Session stream is kept
/// only for the Session open.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Whereabouts {
    /// The Server the Landing stands on.
    pub landing_origin: Origin,
    /// The Session the main view has open, if any.
    pub session: Option<SessionReference>,
    /// The Approval Posture that Session was last seen under
    /// (`ClientModel::held_posture`): a Remote refusing work on it for this
    /// side's Posture Ceiling is said by it.
    pub held_posture: Option<ApprovalPosture>,
}

impl Whereabouts {
    /// The Server of what is in view: the open Session's, and otherwise the
    /// Landing's.
    pub fn origin_in_view(&self) -> &Origin {
        self.session
            .as_ref()
            .map_or(&self.landing_origin, |session| &session.origin)
    }
}

/// One thing a Client asks the runtime to carry out.
pub enum Ask<C: Client> {
    /// What the model asks of a Server, as its entrance answered.
    Model(ClientTransition),
    /// What the runtime carries out of its own: a Session's streams, the
    /// listings, Workspaces, Skills, Attachments and the reads of a
    /// Session's context and a Server's metrics.
    Runtime(RuntimeRequest),
    /// Fetch an Attachment's bytes from `origin` and have the Client turn
    /// them into what it draws as a thumbnail, at what `at` says, answering
    /// with [`crate::Event::Thumbnail`] under `request`.
    Thumbnail {
        request: ThumbnailRequest,
        origin: Origin,
        attachment_id: AttachmentId,
        at: C::DrawnAt,
    },
    /// One of the Client's own requests, of a surface whose requests have
    /// not moved to the runtime, carried out by [`Client::carry_out`].
    Own(C::Request),
    /// End the run: nothing after it is carried out.
    Exit,
}

impl<C: Client> Ask<C> {
    /// Drain the relay searches scheduled by a listing or a login change.
    pub fn discovery(found: &mut shaman_client_model::discovery::FoundMachines) -> Vec<Self> {
        found
            .take_searches()
            .into_iter()
            .map(|(ticket, address)| Self::Runtime(RuntimeRequest::SearchRelay(ticket, address)))
            .collect()
    }
}

impl<C: Client> std::fmt::Debug for Ask<C>
where
    C::Request: std::fmt::Debug,
    C::DrawnAt: std::fmt::Debug,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Model(transition) => formatter.debug_tuple("Model").field(transition).finish(),
            Self::Runtime(request) => formatter.debug_tuple("Runtime").field(request).finish(),
            Self::Thumbnail {
                request,
                origin,
                attachment_id,
                at,
            } => formatter
                .debug_struct("Thumbnail")
                .field("request", request)
                .field("origin", origin)
                .field("attachment_id", attachment_id)
                .field("at", at)
                .finish(),
            Self::Own(request) => formatter.debug_tuple("Own").field(request).finish(),
            Self::Exit => formatter.write_str("Exit"),
        }
    }
}

/// What the runtime carries out of its own, beside what the model asks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeRequest {
    /// The open Session's stream ended for good: drop it, leaving any
    /// attempt to establish it again running.
    EndSubscription,
    /// The Client has no Session open: drop its stream and any attempt to
    /// establish it again. An attach in flight is left alone.
    Detach,
    /// The reader left the Session they were on: as [`Self::Detach`], and
    /// the attach they were waiting on goes too.
    LeaveSession,
    /// Subscribe to the open Session's stream again, unless an attempt is
    /// already in flight.
    Subscribe(SessionReference),
    /// Immediately replace any backed-off subscription attempt for the open
    /// Session's stream with a fresh subscription, as when its Remote answers
    /// again.
    Resubscribe(SessionReference),
    /// Attach `reference`, superseding any attach in flight, and answer with
    /// [`crate::RuntimeEvent::SessionAttached`] or
    /// [`crate::RuntimeEvent::SessionAttachFailed`].
    Attach(SessionReference),
    /// Report a root Session Viewed while beginning its attach.
    ViewAndAttach(SessionReference),
    /// Carry out what the model asks of this machine's Server's updater, or
    /// of its apply helper's journal, answering with
    /// [`crate::RuntimeEvent::Update`].
    Update(shaman_client_model::update::UpdateAsk),
    /// Carry out what the model asks of this Windows machine's Server for
    /// WSL2 discovery, bootstrap, consent, lifecycle, pair-back, update, or
    /// removal, answering with [`crate::RuntimeEvent::Wsl`].
    Wsl(shaman_client_model::wsl::WslAsk),
    RemoteEdit(shaman_protocol::RemoteEdit),
    Interactive(shaman_client_model::interactive::Start),
    VerifyInteractive(shaman_protocol::interactive_pairing::SubmitInteractiveCodeRequest),
    EndInteractive(uuid::Uuid),
    KeepInteractive(Option<uuid::Uuid>),
    Discover(shaman_client_model::discovery::ConnectRequest),
    SearchRelay(shaman_client_model::discovery::ConnectRequest, String),
    RelayEntries(shaman_client_model::relays::Request),
    Pair(shaman_client_model::invite::PairCommand),
    VerifyInvite(shaman_client_model::invite::Verify),
    Identity(shaman_client_model::identity_step::IdentityAsk),
    /// Carry out what the model asks of a Forge: this machine's Server's
    /// administration of its Forge Hosts, or the redacted standing of the
    /// Server an Origin names, answering with [`crate::RuntimeEvent::Forge`].
    Forge(shaman_client_model::integrations::ForgeAsk),
    /// Fetch an image a Forge serves through the Server `media` names,
    /// answering with [`crate::RuntimeEvent::ForgeMediaFetched`] under
    /// `request`.
    FetchForgeMedia {
        request: ForgeMediaRequest,
        media: ForgeMedia,
    },
    /// Fetch the captured still preview bytes for one published visual owned
    /// by `session`, answering with [`crate::RuntimeEvent::VisualStillFetched`]
    /// under `request`.
    FetchVisualStill {
        request: VisualStillRequest,
        session: SessionReference,
        visual_id: VisualId,
    },
    /// Fetch the immutable HTML document and all bound captured assets for one
    /// published visual owned by `session`, answering with
    /// [`crate::RuntimeEvent::VisualDocumentFetched`] under `request`.
    FetchVisualDocument {
        request: VisualDocumentRequest,
        session: SessionReference,
        visual_id: VisualId,
    },
    /// Fetch a standalone offline HTML export for one published visual owned
    /// by `session`, answering with
    /// [`crate::RuntimeEvent::VisualExportFetched`] under `request`.
    FetchVisualExport {
        request: VisualExportRequest,
        session: SessionReference,
        visual_id: VisualId,
    },
    /// Carry out what the Issues browser asks of the Server the ask names,
    /// answering with [`crate::RuntimeEvent::Issues`] under its number.
    Issues(shaman_client_model::issues::IssuesAsk),
    /// Read how several pull requests stand, of the Server the ask names,
    /// answering with [`crate::RuntimeEvent::PullRequestStatuses`] under its
    /// number.
    PullRequestStatuses(shaman_client_model::pull_request_statuses::PullRequestStatusesAsk),
    /// Carry out what the work on pull requests asks of the Server the ask
    /// names, answering with [`crate::RuntimeEvent::Work`] under its number:
    /// once, or, of an action followed, once for each thing heard of it.
    Work(Box<shaman_client_model::pull_request_work::WorkAsk>),
    /// List Sessions as `request` asks, superseding the listing in flight for
    /// its surface and Origin.
    ListSessions(SessionListRequest),
    /// List the Workspaces of the Server `request` names, superseding the
    /// listing in flight.
    ListWorkspaces(WorkspaceListRequest),
    /// Keep a catalog stream open for each of `catalog_origins` and for no
    /// other, and list Sessions as each of `requests` asks.
    ReconcileCatalogOrigins {
        catalog_origins: HashSet<Origin>,
        requests: Vec<SessionListRequest>,
    },
    /// Restart the catalog stream of the recovering Origin `request` names
    /// at once, and list its Sessions again.
    RetryCatalogOrigin(SessionListRequest),
    /// The Client moved the Landing: leave the Session open, drop the Skills
    /// being listed and every Workspace resolution in flight, and keep a
    /// catalog stream open for each of `catalog_origins` and for no other.
    MoveLanding {
        catalog_origins: HashSet<Origin>,
    },
    /// Ask `origin`'s Server to read its Skills again.
    RefreshSkills {
        origin: Origin,
        request: SkillCatalogRequest,
    },
    /// Resolve a Workspace on `origin`'s Server as `surface`'s resolution
    /// `request_id`, superseding what that surface was resolving.
    ResolveWorkspace {
        origin: Origin,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        request: ResolveWorkspaceRequest,
    },
    /// Ask the Client's own Server where a Client with no directory of its own
    /// to begin in opens — the Workspace most recently worked in there, or
    /// `request`'s fallback — as the Landing resolution `request_id`.
    ResolveRecentWorkspace {
        request_id: u64,
        request: RecentWorkspaceRequest,
    },
    /// Ask `origin`'s Server for its Sidekick Workspace, as the Sidekick
    /// resolution `request_id`.
    ResolveSidekickWorkspace {
        origin: Origin,
        request_id: u64,
    },
    /// Stop what `surface` was resolving.
    CancelWorkspaceResolution(WorkspaceResolutionSurface),
    /// Read the host clipboard for `paste`, through the Client.
    ReadClipboard(PasteId),
    /// Upload a pasted image's PNG bytes to `origin`.
    UploadAttachment {
        paste: PasteId,
        origin: Origin,
        png: Vec<u8>,
    },
    /// Ask `origin` whether it still stores each of `attachments`.
    CheckAttachments {
        check: AttachmentCheckId,
        origin: Origin,
        attachments: Vec<AttachmentId>,
    },
    /// Ask `session`'s Provider what fills its context.
    ReadContextBreakdown {
        session: SessionReference,
        request_id: uuid::Uuid,
    },
    /// Ask `session`'s Server for the diffs kept for `activity_id` at
    /// `revision`.
    ReadFileChangeDiffs {
        session: SessionReference,
        activity_id: ActivityId,
        revision: u32,
    },
    /// Ask `origin`'s Server for its Usage Metrics.
    ReadUsageMetrics {
        origin: Origin,
        request_id: uuid::Uuid,
        query: UsageMetricsQuery,
    },
    /// Ask `origin`'s Server for its Insights, and beside them for its Usage
    /// Metrics by Workspace under `workspaces_request_id`.
    ReadInsightsAndWorkspaces {
        origin: Origin,
        request_id: uuid::Uuid,
        query: InsightsQuery,
        workspaces_request_id: uuid::Uuid,
        workspaces: UsageMetricsQuery,
    },
    /// Open `target`, through the Client.
    OpenLink(String),
    /// Ask `origin`'s Server for the children of the directory `request` names.
    ListDirectory {
        origin: Origin,
        listing_id: DirectoryListingId,
        request: ListDirectoryRequest,
    },
    /// Have the Client's own Server keep the Notice of its software-backed
    /// identity key, which hardware could keep instead, dismissed for that
    /// key's fingerprint: across its restarts and for every Client. Nothing
    /// is answered: the Server pushes how the key stands as it keeps it, and
    /// a failure is only logged, the Notice gone here for the run all the same.
    DismissIdentitySoftwareNotice(shaman_protocol::IdentityNoticeDismissal),
    /// Save `description` for `workspace_id` on `origin`'s Server.
    SetWorkspaceDescription {
        origin: Origin,
        workspace_id: WorkspaceId,
        path: PathBuf,
        description: String,
    },
    /// Inspect the linked Worktree `target` on `origin`'s Server before
    /// removing it.
    PreviewCheckoutRemoval {
        origin: Origin,
        request_id: CheckoutRemovalId,
        target: Box<CheckoutRemovalTarget>,
    },
    /// Remove the previewed linked Worktree on `origin`'s Server.
    RemoveCheckout {
        origin: Origin,
        request_id: CheckoutRemovalId,
        request: Box<RemoveCheckoutRequest>,
    },
    /// List and refresh the Model Catalog of the Server `request` names,
    /// superseding any Model listing already in flight.
    ListModels(ModelListRequest),
    /// Ask `session`'s Server to apply an Approval Posture override or follow
    /// the Provider's Setting.
    UpdateApprovalPosture {
        session: SessionReference,
        request: UpdateApprovalPostureRequest,
    },
    /// Ask this Client's own Server to pin or unpin a Setting in its Config
    /// Document, answering with [`crate::RuntimeEvent::SettingMutated`] or
    /// [`crate::RuntimeEvent::SettingMutationFailed`].
    MutateSetting {
        request_id: u64,
        mutation: Box<SettingMutation>,
    },
    /// Ask `session`'s Origin whether it would derive a Title proposal for it,
    /// answering with [`crate::RuntimeEvent::TitleProposalOffered`].
    AskTitleProposalOffer {
        session: SessionReference,
        opening_id: u64,
    },
    /// Ask `session`'s Origin for a derived Title proposal, superseding any
    /// previous derivation in flight and answering with
    /// [`crate::RuntimeEvent::TitleProposed`].
    ProposeSessionTitle {
        session: SessionReference,
        request_id: u64,
    },
    /// Abandon any in-flight Title derivation request.
    CancelTitleProposal,
    /// Save `title` as `session`'s Title on its Origin, answering with
    /// [`crate::RuntimeEvent::SessionTitleSaved`] or
    /// [`crate::RuntimeEvent::SessionTitleSetFailed`].
    SetSessionTitle {
        session: SessionReference,
        title: String,
    },
    /// Delete `session` on its Origin, answering with
    /// [`crate::RuntimeEvent::SessionDeleted`] or
    /// [`crate::RuntimeEvent::SessionDeletionFailed`].
    DeleteSession {
        session: SessionReference,
    },
    /// Set `session`'s Icon to `icon` on its Origin, answering with
    /// [`crate::RuntimeEvent::SessionIconSet`] or
    /// [`crate::RuntimeEvent::SessionIconSetFailed`].
    SetSessionIcon {
        session: SessionReference,
        icon: String,
    },
    /// Set `workspace_id`'s Icon to `icon` on `origin`, answering with
    /// [`crate::RuntimeEvent::WorkspaceIconSet`] or
    /// [`crate::RuntimeEvent::WorkspaceIconSetFailed`].
    SetWorkspaceIcon {
        origin: Origin,
        workspace_id: WorkspaceId,
        icon: String,
    },
}

/// What a Client wants the runtime to keep as things stand, handed on a
/// reply once it has settled (the TUI hands it each time round its loop,
/// once it has drawn): the streams it follows and the timers that wake it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Wants {
    /// The Session the per-tree subscription of Subagents is asked
    /// through, or none: a subscription asked through the same Session is
    /// kept.
    pub subagent_tree: Option<SessionReference>,
    /// A Skill Catalog the Client wants of the Server of what is in view and
    /// does not hold, listed unless that very listing is in flight; none asks nothing.
    pub skills: Option<SkillCatalogRequest>,
    /// What the Client wants to know of the Agent the Landing's Server gives a
    /// Session naming none, asked unless that very ask is in flight and
    /// answered with [`crate::RuntimeEvent::NewSessionAgentRead`]; none asks
    /// nothing.
    pub new_session_agent: Option<NewSessionAgentRequest>,
    /// The thumbnail fetches whose answers the Client still waits on; any
    /// other in flight is stopped.
    pub thumbnails: HashSet<ThumbnailRequest>,
    /// The fetches of a Forge's images whose answers the Client still waits
    /// on; any other in flight is stopped.
    pub forge_media: HashSet<ForgeMediaRequest>,
    /// The fetches of published visual still previews whose answers the Client
    /// still waits on; any other in flight is stopped.
    pub visual_stills: HashSet<VisualStillRequest>,
    /// The fetches of published visual document + asset bundles whose answers
    /// the Client still waits on; any other in flight is stopped.
    pub visual_documents: HashSet<VisualDocumentRequest>,
    /// The fetches of standalone HTML visual exports whose answers the Client
    /// still waits on; any other in flight is stopped.
    pub visual_exports: HashSet<VisualExportRequest>,
    /// The Remote Origins whose loss is inside the 1-second silent handoff
    /// window, answered once with [`crate::RuntimeEvent::ReconnectingElapsed`].
    pub awaiting_reconnecting: BTreeSet<Origin>,
    /// The Origins whose loss the Client holds back from the reader for its
    /// final grace (3 s for Remotes, 1 s for Local), each of which is answered
    /// once with [`crate::RuntimeEvent::GraceElapsed`].
    pub awaiting_grace: BTreeSet<Origin>,
    /// When an opening Session still loading is to say so, answered with
    /// [`crate::RuntimeEvent::OpeningLoadingDelayElapsed`].
    pub opening_loading: Option<Instant>,
    /// When the Subagent tree still arriving is to say so, answered with
    /// [`crate::RuntimeEvent::TreeLoadingDelayElapsed`].
    pub tree_loading: Option<Instant>,
    /// When the earliest held outcome Notification (`Failed` or `Finished`) is
    /// due to fire, answered with
    /// [`crate::RuntimeEvent::NotificationHoldElapsed`].
    pub notification_hold: Option<Instant>,
    /// Whether anything the Client shows moves of its own accord, which a
    /// [`crate::RuntimeEvent::Tick`] answers each period while it does.
    pub ticking: bool,
}
