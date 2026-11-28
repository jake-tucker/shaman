//! What a Client hands the runtime: what to carry out, where the Client
//! stands as it asks, and what it wants kept.

use std::{
    collections::{BTreeSet, HashSet},
    time::Instant,
};

use shaman_client_model::{
    attachments::{AttachmentCheckId, PasteId, ThumbnailRequest},
    entrance::ClientTransition,
    listing::SessionListRequest,
    workspaces::{WorkspaceListRequest, WorkspaceResolutionSurface},
};
use shaman_protocol::{
    AttachmentId, InsightsQuery, Outlook, ResolveWorkspaceRequest, SessionReference,
    SkillCatalogRequest, UsageMetricsQuery,
};

use crate::Client;

/// What a Client hands back for an event, or for something its reader did:
/// where it stands now, what to carry out, in order, and what it wants kept
/// once that is carried out, where it says.
///
/// Every event the runtime hands out is answered by one reply, the next the
/// runtime is handed: an attach answered or a Session created is adopted by
/// the Session that reply says is open.
pub struct Reply<C: Client> {
    pub standing: Standing,
    pub asks: Vec<Ask<C>>,
    /// What to keep, for a Client that says so with each reply; one that
    /// says so once it has settled, as the TUI does once it has drawn, hands
    /// it to [`crate::Runtime::keep`] instead.
    pub wants: Option<Wants>,
}

impl<C: Client> Reply<C> {
    /// Nothing to carry out, the Client standing as `standing` says.
    pub fn standing(standing: Standing) -> Self {
        Self::asking(standing, [])
    }

    /// `asks`, the Client standing as `standing` says.
    pub fn asking(standing: Standing, asks: impl IntoIterator<Item = Ask<C>>) -> Self {
        Self {
            standing,
            asks: asks.into_iter().collect(),
            wants: None,
        }
    }

    /// This reply, wanting `wants` kept once it is carried out.
    pub fn wanting(mut self, wants: Wants) -> Self {
        self.wants = Some(wants);
        self
    }
}

/// Where a Client stands, which the runtime reads a Server's answers by: an
/// answer from a Server the Outlook has turned from is dropped, and a
/// Session stream is kept only for the Session open.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Standing {
    /// The Server the Client is turned toward.
    pub outlook: Outlook,
    /// The Session the main view has open, if any.
    pub session: Option<SessionReference>,
}

/// One thing a Client asks the runtime to carry out.
pub enum Ask<C: Client> {
    /// What the model asks of a Server, as its entrance answered.
    Model(ClientTransition),
    /// What the runtime carries out of its own: a Session's streams, the
    /// listings, Workspaces, Skills, Attachments and the reads of a
    /// Session's context and a Server's metrics.
    Runtime(RuntimeRequest),
    /// Fetch an Attachment's bytes from `origin` and have the Client make
    /// what it draws them as, as `ask` says, answering with
    /// [`crate::Event::Picture`] under `request`.
    Picture {
        request: ThumbnailRequest,
        origin: Outlook,
        attachment_id: AttachmentId,
        ask: C::PictureAsk,
    },
    /// One of the Client's own requests, of a surface whose requests have
    /// not moved to the runtime, carried out by [`Client::carry_out`].
    Own(C::Request),
    /// End the run: nothing after it is carried out.
    Exit,
}

impl<C: Client> std::fmt::Debug for Ask<C>
where
    C::Request: std::fmt::Debug,
    C::PictureAsk: std::fmt::Debug,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Model(transition) => formatter.debug_tuple("Model").field(transition).finish(),
            Self::Runtime(request) => formatter.debug_tuple("Runtime").field(request).finish(),
            Self::Picture {
                request,
                origin,
                attachment_id,
                ask,
            } => formatter
                .debug_struct("Picture")
                .field("request", request)
                .field("origin", origin)
                .field("attachment_id", attachment_id)
                .field("ask", ask)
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
    /// Attach `reference`, superseding any attach in flight, and answer with
    /// [`crate::RuntimeEvent::SessionAttached`] or
    /// [`crate::RuntimeEvent::SessionAttachFailed`].
    Attach(SessionReference),
    /// Report a root Session Viewed while beginning its attach.
    ViewAndAttach(SessionReference),
    /// List Sessions as `request` asks, superseding the listing in flight for
    /// its surface and Origin.
    ListSessions(SessionListRequest),
    /// List the Workspaces of the Server `request` names, superseding the
    /// listing in flight.
    ListWorkspaces(WorkspaceListRequest),
    /// Keep a catalog stream open for each of `catalog_origins` and for no
    /// other, and list Sessions as each of `requests` asks.
    ReconcileCatalogOrigins {
        catalog_origins: HashSet<Outlook>,
        requests: Vec<SessionListRequest>,
    },
    /// Restart the catalog stream of the recovering Origin `request` names
    /// at once, and list its Sessions again.
    RetryCatalogOrigin(SessionListRequest),
    /// The Client turned its Outlook: leave the Session open, drop the
    /// Skills being listed and every Workspace resolution in flight, and
    /// keep a catalog stream open for each of `catalog_origins` and for no
    /// other.
    TurnOutlook { catalog_origins: HashSet<Outlook> },
    /// Ask `outlook`'s Server to read its Skills again.
    RefreshSkills {
        outlook: Outlook,
        request: SkillCatalogRequest,
    },
    /// Resolve a Workspace on `outlook`'s Server as `surface`'s resolution
    /// `request_id`, superseding what that surface was resolving.
    ResolveWorkspace {
        outlook: Outlook,
        surface: WorkspaceResolutionSurface,
        request_id: u64,
        request: ResolveWorkspaceRequest,
    },
    /// Ask `outlook`'s Server for its Sidekick Workspace, as the Sidekick
    /// resolution `request_id`.
    ResolveSidekickWorkspace { outlook: Outlook, request_id: u64 },
    /// Stop what `surface` was resolving.
    CancelWorkspaceResolution(WorkspaceResolutionSurface),
    /// Read the host clipboard for `paste`, through the Client.
    ReadClipboard(PasteId),
    /// Upload a pasted image's PNG bytes to `origin`.
    UploadAttachment {
        paste: PasteId,
        origin: Outlook,
        png: Vec<u8>,
    },
    /// Ask `origin` whether it still stores each of `attachments`.
    CheckAttachments {
        check: AttachmentCheckId,
        origin: Outlook,
        attachments: Vec<AttachmentId>,
    },
    /// Ask `session`'s Provider what fills its context.
    ReadContextBreakdown {
        session: SessionReference,
        request_id: uuid::Uuid,
    },
    /// Ask `origin`'s Server for its Usage Metrics.
    ReadUsageMetrics {
        origin: Outlook,
        request_id: uuid::Uuid,
        query: UsageMetricsQuery,
    },
    /// Ask `origin`'s Server for its Insights, and beside them for its Usage
    /// Metrics by Workspace under `workspaces_request_id`.
    ReadInsightsAndWorkspaces {
        origin: Outlook,
        request_id: uuid::Uuid,
        query: InsightsQuery,
        workspaces_request_id: uuid::Uuid,
        workspaces: UsageMetricsQuery,
    },
    /// Open `target`, through the Client.
    OpenLink(String),
}

/// What a Client wants the runtime to keep as things stand, handed once it
/// has settled (the TUI hands it each time round its loop, once it has
/// drawn): the streams it follows and the timers that wake it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Wants {
    /// The Session the per-tree subscription of Subagents is asked
    /// through, or none: a subscription asked through the same Session is
    /// kept.
    pub subagent_tree: Option<SessionReference>,
    /// A Skill Catalog of the Outlook's Server the Client wants and does not
    /// hold, listed unless that very listing is in flight; none asks nothing.
    pub skills: Option<SkillCatalogRequest>,
    /// The thumbnail fetches whose answers the Client still waits on; any
    /// other in flight is stopped.
    pub thumbnails: HashSet<ThumbnailRequest>,
    /// The Origins whose loss the Client holds back from the reader for a
    /// grace, each of which is answered once with
    /// [`crate::RuntimeEvent::GraceElapsed`].
    pub awaiting_grace: BTreeSet<Outlook>,
    /// When an opening Session still loading is to say so, answered with
    /// [`crate::RuntimeEvent::OpeningLoadingDelayElapsed`].
    pub opening_loading: Option<Instant>,
    /// When the Subagent tree still arriving is to say so, answered with
    /// [`crate::RuntimeEvent::TreeLoadingDelayElapsed`].
    pub tree_loading: Option<Instant>,
    /// Whether anything the Client shows moves of its own accord, which a
    /// [`crate::RuntimeEvent::Tick`] answers each period while it does.
    pub ticking: bool,
}
