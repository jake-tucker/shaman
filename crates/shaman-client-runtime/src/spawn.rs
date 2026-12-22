//! The work the runtime spawns to carry out what a Client asks, and the
//! answers each comes back with.

use std::{future::Future, path::PathBuf};

use anyhow::{Result, anyhow};
use shaman_client_model::{
    agent_selection::NewSessionAgentRequest,
    attachments::{AttachmentCheckId, PasteId, ThumbnailRequest},
    compaction::compaction_refusal_text,
    context::ContextBreakdownRefusal,
    directory_browser::DirectoryListingId,
    events::{ManagedEvent, SessionEvent, SubagentTreeEvent},
    file_diffs::FileChangeDiffFailure,
    forge_media::{ForgeMediaBytes, ForgeMediaFailure, ForgeMediaRequest},
    integrations::ForgeFailure,
    listing::SessionListRequest,
    metrics::MetricsReadRefusal,
    model_picker::ModelListRequest,
    pull_request_work::{WorkAnswer, WorkAsk, WorkFailure, WorkRequest, WorkResponse},
    session::AttachFailure,
    submission::{CreationAttempt, PreparationAttempt, PreparationFailure},
    visuals::{
        VisualCapturedAsset, VisualDocumentBundle, VisualDocumentRequest, VisualExportBytes,
        VisualExportFailure, VisualExportRequest, VisualStillBytes, VisualStillFailure,
        VisualStillRequest,
    },
    workspaces::{WorkspaceListRequest, WorkspaceResolutionSurface},
    worktree_picker::CheckoutRemovalId,
};
use shaman_managed_client::{
    Administration, NotReached, Parking, PayloadTooLarge, RecoveryBackoff,
    SessionCatalogSubscription, SessionCommands, SessionStreamError, SessionSubscription,
};
use shaman_protocol::{
    Activity, ActivityId, AdmitPromptRequest, AgentSelection, AgentSelectionOperationId,
    ApprovalId, ApprovalOutcome, AttachmentId, CheckoutRemovalTarget, CompactSessionRequest,
    CreateSessionRequest, Decision, InsightsQuery, LandingChoice, ListDirectoryRequest,
    ManualCompactionRefusal, ModelCatalog, MoveOutcome, MoveSessionRequest, NewSessionAgent,
    Origin, PrepareCheckoutResult, PromptId, QuestionnaireId, QuestionnaireOutcome,
    QuestionnaireSubmission, RemoveCheckoutRequest, RemoveCheckoutResult, ResolvedWorkspace,
    SessionError, SessionErrorCode, SessionId, SessionListItem, SessionReference, SessionSnapshot,
    SettingMutation, SkillCatalog, SkillCatalogRequest, UpdateAgentSelectionRequest,
    UpdateApprovalPostureRequest, UsageMetricsQuery, ViewSessionOperationId, ViewSessionRequest,
    WorkspaceId, WorkspaceListing,
};
use tokio::{
    sync::mpsc::{UnboundedSender, unbounded_channel},
    task::JoinHandle,
};

use crate::{Client, Refusals, RuntimeEvent, attach::AttachOperationId, refusals::peer_refusal};

/// What spawned work answers the runtime with, before the runtime hands
/// anything out.
pub(crate) enum Arrival {
    Submission(SubmissionResult),
    Picker(ListingOrAttach),
    Skills(SkillCatalogResult),
    NewSessionAgent {
        request: NewSessionAgentRequest,
        said: Option<NewSessionAgent>,
    },
    Workspace(WorkspaceResolutionResult),
    Catalog {
        origin: Origin,
        id: u64,
        event: ManagedEvent,
    },
    CatalogEnded {
        origin: Origin,
        id: u64,
    },
    Tree {
        through: SessionReference,
        event: SubagentTreeEvent,
    },
    /// A Session's stream a subscription task established.
    Connected {
        reference: SessionReference,
        subscription: SessionSubscription,
    },
    /// An answer handed out as it came.
    Answer(RuntimeEvent),
}

/// Where spawned work answers the runtime, and how it says what a Remote
/// refused: in the words every Client says it in, by what is known as the
/// refusal comes.
#[derive(Clone)]
pub(crate) struct Arrivals {
    sender: UnboundedSender<Arrival>,
    refusals: Refusals,
}

impl Arrivals {
    pub(crate) fn new(sender: UnboundedSender<Arrival>) -> Self {
        Self {
            sender,
            refusals: Refusals::default(),
        }
    }

    /// Sends `arrival`, refused only once the run has ended.
    pub(crate) fn send(&self, arrival: Arrival) -> Result<(), ()> {
        self.sender.send(arrival).map_err(drop)
    }

    fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }

    /// Waits until the run has ended, and nothing sent would be taken.
    pub(crate) async fn closed(&self) {
        self.sender.closed().await;
    }

    /// How a refusal is said, which follows what is known as it comes to be.
    pub(crate) const fn refusals(&self) -> &Refusals {
        &self.refusals
    }

    /// Why `origin` did not do what was asked of it, as a reader is told.
    fn said(&self, origin: &Origin, error: &anyhow::Error) -> String {
        self.refusals.said(origin, error)
    }

    /// Why `session`'s Server did not do the work asked of `session`.
    fn said_of(&self, session: &SessionReference, error: &anyhow::Error) -> String {
        self.refusals.said_of(session, error)
    }
}

/// What a thumbnail fetch came to, the Client's drawable made.
pub(crate) struct ThumbnailArrival<C: Client> {
    pub(crate) request: ThumbnailRequest,
    pub(crate) attachment_id: AttachmentId,
    pub(crate) at: C::DrawnAt,
    pub(crate) drawable: Option<C::Drawable>,
}

pub(crate) enum SubmissionResult {
    CheckoutPrepared {
        origin: Origin,
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        result: Box<PrepareCheckoutResult>,
    },
    CheckoutPreparationFailed {
        origin: Origin,
        attempt: PreparationAttempt,
        prompt_id: PromptId,
        failure: PreparationFailure,
    },
    SessionCreated {
        origin: Origin,
        snapshot: Box<SessionSnapshot>,
    },
    PromptAdmitted {
        session: SessionReference,
        prompt_id: PromptId,
    },
    PromptDeliveryFailed {
        origin: Origin,
        session: Option<SessionReference>,
        creation_attempt: Option<CreationAttempt>,
        prompt_id: PromptId,
        code: Option<SessionErrorCode>,
        error: String,
    },
    /// What succeeded reaches every Client on the Session's stream, so it
    /// is answered with nothing.
    OperationSucceeded,
    /// A Session this Client asked to settle was settled.
    SessionSettled(SessionReference),
    OperationFailed {
        /// The Session open when it was asked for, whose composer its failure
        /// is said beneath, if that is still the one open.
        asked_from: Option<SessionReference>,
        error: String,
    },
    /// What the Session's Server made of a Move this Client asked of it.
    SessionMoved {
        session: SessionReference,
        outcome: Box<MoveOutcome>,
    },
    /// Cancelling `prompt_id` in `session` was refused by its Server or could
    /// not be asked.
    PromptCancelFailed {
        session: SessionReference,
        prompt_id: PromptId,
        error: String,
    },
    /// The Session's Server refused a Move this Client asked of it, or could
    /// not be asked.
    SessionMoveFailed {
        session: SessionReference,
        error: String,
    },
    AgentSelectionUpdated {
        session: SessionReference,
        operation_id: AgentSelectionOperationId,
        selection: AgentSelection,
    },
    AgentSelectionUpdateFailed {
        session: SessionReference,
        operation_id: AgentSelectionOperationId,
        error: String,
    },
    ApprovalReconciled {
        session: SessionReference,
        id: ApprovalId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
    },
    QuestionnaireReconciled {
        session: SessionReference,
        id: QuestionnaireId,
        snapshot: Option<Box<SessionSnapshot>>,
        error: Option<String>,
    },
    WorkspaceDescriptionSetFailed {
        origin: Origin,
        workspace_id: WorkspaceId,
        error: String,
    },
    CheckoutRemoval {
        origin: Origin,
        request_id: CheckoutRemovalId,
        result: Result<Box<RemoveCheckoutResult>, String>,
    },
}

/// What a listing of Sessions or Workspaces, or an attach, answered.
pub(crate) enum ListingOrAttach {
    Listed {
        request: SessionListRequest,
        sessions: Vec<SessionListItem>,
    },
    ListingFailed {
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
    ModelsListed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    ModelsRefreshed {
        request: ModelListRequest,
        catalog: ModelCatalog,
    },
    ModelListingFailed {
        request: ModelListRequest,
        error: String,
    },
    Attached {
        reference: SessionReference,
        operation: AttachOperationId,
        snapshot: Box<SessionSnapshot>,
        subscription: SessionSubscription,
    },
    AttachFailed {
        reference: SessionReference,
        operation: AttachOperationId,
        failure: AttachFailure,
    },
}

pub(crate) enum SkillCatalogResult {
    Listed {
        origin: Origin,
        request: SkillCatalogRequest,
        catalog: SkillCatalog,
    },
    Failed {
        origin: Origin,
        request: SkillCatalogRequest,
        error: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum SkillCatalogOperation {
    List,
    Refresh,
}

pub(crate) struct WorkspaceResolutionResult {
    pub(crate) origin: Origin,
    pub(crate) surface: WorkspaceResolutionSurface,
    pub(crate) request_id: u64,
    pub(crate) result: Result<ResolvedWorkspace, String>,
}

pub(crate) fn spawn_origin_catalog_forwarder(
    mut subscription: SessionCatalogSubscription,
    origin: Origin,
    id: u64,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(event) = subscription.next().await {
            if arrivals
                .send(Arrival::Catalog {
                    origin: origin.clone(),
                    id,
                    event,
                })
                .is_err()
            {
                return;
            }
        }
        let _ = arrivals.send(Arrival::CatalogEnded { origin, id });
    })
}

/// Replaces one recovering Remote's catalog stream on explicit user retry
/// (`"Try again"`), signalling explicit wake intent (`?wake=true`) before
/// opening the SSE catalog stream and before notifying `wake_done` so any
/// paired `list_sessions` (`Passive`) never races ahead of `?wake=true`
/// (ADR-0104).
pub(crate) fn spawn_origin_catalog_retry_forwarder(
    administration: Administration,
    origin_client: shaman_managed_client::OriginClient,
    origin: Origin,
    id: u64,
    wake_done: tokio::sync::oneshot::Sender<()>,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Origin::Remote(ref name) = origin {
            let _ = administration.probe_remote_with_wake(name, true).await;
        }
        let _ = wake_done.send(());
        let mut subscription = origin_client.subscribe_catalog();
        while let Some(event) = subscription.next().await {
            if arrivals
                .send(Arrival::Catalog {
                    origin: origin.clone(),
                    id,
                    event,
                })
                .is_err()
            {
                return;
            }
        }
        let _ = arrivals.send(Arrival::CatalogEnded { origin, id });
    })
}

pub(crate) fn spawn_workspace_resolution(
    origin: Origin,
    surface: WorkspaceResolutionSurface,
    request_id: u64,
    resolution: impl Future<Output = Result<ResolvedWorkspace>> + Send + 'static,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = resolution
            .await
            .map_err(|error| arrivals.said(&origin, &error));
        let _ = arrivals.send(Arrival::Workspace(WorkspaceResolutionResult {
            origin,
            surface,
            request_id,
            result,
        }));
    })
}

/// Uploads a pasted image and answers the paste with what the Server stored
/// it as, or why it did not.
pub(crate) fn spawn_attachment_upload(
    commands: SessionCommands,
    paste: PasteId,
    png: Vec<u8>,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let answer = match commands.upload_attachment(png).await {
            Ok(descriptor) => RuntimeEvent::AttachmentUploaded { paste, descriptor },
            Err(error) => {
                tracing::warn!("could not upload a pasted image: {error:#}");
                RuntimeEvent::AttachmentUploadFailed {
                    paste,
                    reason: upload_failure_reason(&error),
                }
            }
        };
        let _ = arrivals.send(Arrival::Answer(answer));
    });
}

/// Fetches an Attachment's bytes and has the Client turn them into its
/// thumbnail, answering with it or with the failure that leaves the
/// Attachment's dimmed line standing.
pub(crate) fn spawn_thumbnail<C: Client>(
    commands: SessionCommands,
    request: ThumbnailRequest,
    attachment_id: AttachmentId,
    at: C::DrawnAt,
    thumbnails: UnboundedSender<ThumbnailArrival<C>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let fetched = commands.fetch_attachment(&attachment_id).await;
        let answer = thumbnail_answer::<C>(request, attachment_id, at, fetched).await;
        let _ = thumbnails.send(answer);
    })
}

/// What a thumbnail fetch answers once its bytes are in, or are not: what
/// the Client turned them into, made on a blocking worker rather than the
/// runtime's thread, or its failure, which is the Log's to record and no
/// Notice's (ADR 0038). Either names the request that asked, which alone
/// may take it, and what it was asked at, even where the worker failed.
pub(crate) async fn thumbnail_answer<C: Client>(
    request: ThumbnailRequest,
    attachment_id: AttachmentId,
    at: C::DrawnAt,
    fetched: Result<(String, Vec<u8>)>,
) -> ThumbnailArrival<C> {
    let made = match fetched {
        Ok((_, bytes)) => {
            let drawn_at = at.clone();
            tokio::task::spawn_blocking(move || C::drawable(&drawn_at, bytes))
                .await
                .map_err(anyhow::Error::from)
                .and_then(|made| made)
        }
        Err(error) => Err(error),
    };
    let drawable = match made {
        Ok(drawable) => Some(drawable),
        Err(error) => {
            tracing::warn!("could not make a thumbnail of attachment {attachment_id}: {error:#}");
            None
        }
    };
    ThumbnailArrival {
        request,
        attachment_id,
        at,
        drawable,
    }
}

/// Asks whether each Attachment a recalled Prompt binds is still stored, and
/// answers the check with those that are not, or with why it could not ask.
pub(crate) fn spawn_attachment_check(
    commands: SessionCommands,
    check: AttachmentCheckId,
    attachments: Vec<AttachmentId>,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = missing_attachments(&commands, attachments)
            .await
            .map_err(|error| format!("{error:#}"));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::AttachmentsChecked {
            check,
            result,
        }));
    });
}

pub(crate) fn spawn_context_breakdown_read(
    commands: SessionCommands,
    session_id: SessionId,
    request_id: uuid::Uuid,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .context_breakdown(session_id)
            .await
            .map_err(|error| context_breakdown_refusal(&error));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::ContextBreakdownRead {
            request_id,
            result,
        }));
    });
}

/// Asks `session`'s Server for the diffs kept for `activity_id` at `revision`.
/// Classifies a pairing/relay connection failure on a Remote as
/// [`FileChangeDiffFailure::RemoteUnreachable`] so the model waits for the
/// Remote to answer again and loads automatically.
pub(crate) fn spawn_file_change_diffs_read(
    commands: SessionCommands,
    session: SessionReference,
    activity_id: ActivityId,
    revision: u32,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .file_change_diffs(session.session_id, activity_id)
            .await
            .map_err(|error| file_change_diff_failure(&session.origin, &error));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::FileChangeDiffsRead {
            session,
            activity_id,
            revision,
            result,
        }));
    });
}

fn file_change_diff_failure(origin: &Origin, error: &anyhow::Error) -> FileChangeDiffFailure {
    if origin.remote_name().is_some()
        && error.downcast_ref::<SessionError>().is_some_and(|refusal| {
            matches!(
                refusal.code,
                SessionErrorCode::PairingConnectionFailed
                    | SessionErrorCode::RelayCapReached
                    | SessionErrorCode::RelayLoginNeeded
                    | SessionErrorCode::RelayDifferentAccounts
                    | SessionErrorCode::ServerUnreachable
            )
        })
    {
        return FileChangeDiffFailure::RemoteUnreachable;
    }
    FileChangeDiffFailure::Failed(format!("{error:#}"))
}

/// Asks the Server `commands` names for its Usage Metrics. Nothing aborts
/// it: an answer the view no longer awaits is told apart by its request and
/// moves nothing.
pub(crate) fn spawn_usage_metrics_read(
    commands: SessionCommands,
    query: UsageMetricsQuery,
    request_id: uuid::Uuid,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .usage_metrics(&query)
            .await
            .map(Box::new)
            .map_err(|error| usage_metrics_refusal(&error));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::UsageMetricsRead {
            request_id,
            result,
        }));
    });
}

/// Asks the Server `commands` names for its Insights, on the terms its
/// Usage Metrics are asked for, answering on the same channel.
pub(crate) fn spawn_insights_read(
    commands: SessionCommands,
    query: InsightsQuery,
    request_id: uuid::Uuid,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .insights(&query)
            .await
            .map(Box::new)
            .map_err(|error| usage_metrics_refusal(&error));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::InsightsRead {
            request_id,
            result,
        }));
    });
}

/// Why a Server gave no Usage Metrics or Insights: in its own words where
/// it refused, and a plain account where it could not be asked at all.
pub(crate) fn usage_metrics_refusal(error: &anyhow::Error) -> MetricsReadRefusal {
    match error.downcast_ref::<SessionError>() {
        Some(refusal) => MetricsReadRefusal::Refused(refusal.message.clone()),
        None => MetricsReadRefusal::Failed(format!("{error:#}")),
    }
}

/// Why the server gave no Context Breakdown: an unsupported Provider and an
/// unavailable breakdown (e.g. Provider not running with no recorded snapshot)
/// are told apart so surfaces can show the Session's Context Fill beside the
/// explanation instead of a red error.
pub(crate) fn context_breakdown_refusal(error: &anyhow::Error) -> ContextBreakdownRefusal {
    match error.downcast_ref::<SessionError>() {
        Some(refusal) if refusal.code == SessionErrorCode::ContextBreakdownUnsupported => {
            ContextBreakdownRefusal::Unsupported
        }
        Some(refusal) if refusal.code == SessionErrorCode::ContextBreakdownUnavailable => {
            ContextBreakdownRefusal::Unavailable(refusal.message.clone())
        }
        Some(refusal) => ContextBreakdownRefusal::Failed(refusal.message.clone()),
        None => ContextBreakdownRefusal::Failed(format!("{error:#}")),
    }
}

/// Those of `attachments` the Server no longer stores, in the order asked.
async fn missing_attachments(
    commands: &SessionCommands,
    attachments: Vec<AttachmentId>,
) -> Result<Vec<AttachmentId>> {
    let mut missing = Vec::new();
    for attachment in attachments {
        if !commands.attachment_exists(&attachment).await? {
            missing.push(attachment);
        }
    }
    Ok(missing)
}

/// The words a failed upload is shown in: the Server's own when it refused,
/// and a plain account where it could not be asked at all.
pub(crate) fn upload_failure_reason(error: &anyhow::Error) -> String {
    error.downcast_ref::<SessionError>().map_or_else(
        || "Could not upload the image".to_owned(),
        |refusal| refusal.message.clone(),
    )
}

pub(crate) fn spawn_checkout_preparation(
    commands: SessionCommands,
    origin: Origin,
    attempt: PreparationAttempt,
    prompt_id: PromptId,
    request: shaman_protocol::PrepareCheckoutRequest,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = match commands.prepare_checkout(request).await {
            Ok(result) => SubmissionResult::CheckoutPrepared {
                origin,
                attempt,
                prompt_id,
                result: Box::new(result),
            },
            Err(error) => SubmissionResult::CheckoutPreparationFailed {
                failure: PreparationFailure {
                    // No Server was reached to answer it: this machine's
                    // own, which every request goes through, was not there.
                    server_not_reached: error
                        .chain()
                        .any(|cause| cause.downcast_ref::<NotReached>().is_some()),
                    forbidden: peer_refusal(&error).is_some(),
                    error: arrivals.said(&origin, &error),
                },
                origin,
                attempt,
                prompt_id,
            },
        };
        let _ = arrivals.send(Arrival::Submission(result));
    });
}

pub(crate) fn spawn_session_creation(
    commands: SessionCommands,
    origin: Origin,
    attempt: CreationAttempt,
    request: CreateSessionRequest,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    let prompt_id = request.prompt.id;
    spawn_prompt_delivery(
        origin.clone(),
        None,
        Some(attempt),
        prompt_id,
        arrivals,
        async move {
            let created = commands.create_session(request).await?;
            Ok(SubmissionResult::SessionCreated {
                origin,
                snapshot: Box::new(created),
            })
        },
    )
}

pub(crate) fn spawn_prompt_admission(
    commands: SessionCommands,
    session: SessionReference,
    request: AdmitPromptRequest,
    arrivals: Arrivals,
) {
    let prompt_id = request.prompt.id;
    let origin = session.origin.clone();
    drop(spawn_prompt_delivery(
        origin,
        Some(session.clone()),
        None,
        prompt_id,
        arrivals,
        async move {
            let prompt = commands.admit_prompt(session.session_id, request).await?;
            Ok(SubmissionResult::PromptAdmitted {
                session,
                prompt_id: prompt.id,
            })
        },
    ));
}

/// Delivers a Prompt, reporting any transport failure against `prompt_id` so
/// the composer can restore the text the user submitted.
fn spawn_prompt_delivery(
    origin: Origin,
    session: Option<SessionReference>,
    creation_attempt: Option<CreationAttempt>,
    prompt_id: PromptId,
    arrivals: Arrivals,
    deliver: impl Future<Output = Result<SubmissionResult>> + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = deliver.await.unwrap_or_else(|error| {
            let code = error.downcast_ref::<SessionError>().map(|error| error.code);
            SubmissionResult::PromptDeliveryFailed {
                error: match &session {
                    Some(session) => arrivals.said_of(session, &error),
                    None => arrivals.said(&origin, &error),
                },
                origin,
                session,
                creation_attempt,
                prompt_id,
                code,
            }
        });
        let _ = arrivals.send(Arrival::Submission(result));
    })
}

pub(crate) fn spawn_skill_catalog_operation(
    commands: SessionCommands,
    origin: Origin,
    request: SkillCatalogRequest,
    arrivals: Arrivals,
    operation: SkillCatalogOperation,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let response = match operation {
            SkillCatalogOperation::List => commands.list_skills(request.clone()).await,
            SkillCatalogOperation::Refresh => commands.refresh_skills(request.clone()).await,
        };
        let result = match response {
            Ok(catalog) => SkillCatalogResult::Listed {
                origin,
                request,
                catalog,
            },
            Err(error) => SkillCatalogResult::Failed {
                error: arrivals.said(&origin, &error),
                origin,
                request,
            },
        };
        let _ = arrivals.send(Arrival::Skills(result));
    })
}

/// Asks the Server `request` names what it gives a Session naming no Agent.
pub(crate) fn spawn_new_session_agent_reading(
    commands: SessionCommands,
    request: NewSessionAgentRequest,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let said = commands
            .health()
            .await
            .ok()
            .map(|health| health.new_session_agent());
        let _ = arrivals.send(Arrival::NewSessionAgent { request, said });
    })
}

/// Has the Client's own Server remember what is chosen on the Landing, in the
/// order it is chosen, and tells the Client of each it could not. Must be
/// made on the tokio runtime it is to run on.
pub(crate) fn spawn_landing_choices(
    arrivals: Arrivals,
) -> UnboundedSender<(Administration, LandingChoice)> {
    let (choices, mut chosen) = unbounded_channel::<(Administration, LandingChoice)>();
    tokio::spawn(async move {
        while let Some((administration, choice)) = chosen.recv().await {
            if let Err(error) = administration.remember_landing_choice(&choice).await {
                let error = arrivals.said(&Origin::Local, &error);
                let _ = arrivals.send(Arrival::Answer(RuntimeEvent::LandingChoiceNotRemembered(
                    error,
                )));
            }
        }
    });
    choices
}

pub(crate) fn spawn_agent_selection_update(
    commands: SessionCommands,
    session: SessionReference,
    request: UpdateAgentSelectionRequest,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let operation_id = request.operation_id;
        let result = match commands
            .update_agent_selection(session.session_id, request)
            .await
        {
            Ok(selection) => SubmissionResult::AgentSelectionUpdated {
                session,
                operation_id,
                selection,
            },
            Err(error) => SubmissionResult::AgentSelectionUpdateFailed {
                error: arrivals.said(&session.origin, &error),
                session,
                operation_id,
            },
        };
        let _ = arrivals.send(Arrival::Submission(result));
    });
}

pub(crate) fn replace_listing<Request: Clone>(
    active: &mut Option<(Request, JoinHandle<()>)>,
    request: Request,
    spawn: impl FnOnce(Request) -> JoinHandle<()>,
) {
    if let Some((_, task)) = active.take() {
        task.abort();
    }
    let task = spawn(request.clone());
    *active = Some((request, task));
}

pub(crate) fn finish_listing<Request: PartialEq>(
    active: &mut Option<(Request, JoinHandle<()>)>,
    completed: &Request,
) {
    if active
        .as_ref()
        .is_some_and(|(request, _)| request == completed)
    {
        *active = None;
    }
}

/// Why a Session listing failed: the Server's own refusal where it answered
/// one, and a plain account where the Server could not be reached or answered
/// unreadably.
pub(crate) fn session_listing_failure_reason(error: &anyhow::Error) -> String {
    if let Some(refusal) = error.downcast_ref::<SessionError>() {
        return refusal.message.clone();
    }
    if error.downcast_ref::<NotReached>().is_some() {
        return "Could not reach the server to load sessions".to_owned();
    }
    "Could not load sessions".to_owned()
}

/// Why a Workspace listing failed: the Server's own refusal where it answered
/// one, and a plain account where the Server could not be reached or answered
/// unreadably.
pub(crate) fn workspace_listing_failure_reason(error: &anyhow::Error) -> String {
    if let Some(refusal) = error.downcast_ref::<SessionError>() {
        return refusal.message.clone();
    }
    if error.downcast_ref::<NotReached>().is_some() {
        return "Could not reach the server to load workspaces".to_owned();
    }
    "Could not load workspaces".to_owned()
}

pub(crate) fn spawn_session_listing(
    commands: SessionCommands,
    request: SessionListRequest,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    spawn_session_listing_after(commands, request, None, arrivals)
}

/// Like [`spawn_session_listing`], waiting on `after` (such as an explicit
/// `?wake=true` retry probe) before issuing `GET /v1/sessions` so a passive
/// listing never races ahead of explicit wake intent.
pub(crate) fn spawn_session_listing_after(
    commands: SessionCommands,
    request: SessionListRequest,
    after: Option<tokio::sync::oneshot::Receiver<()>>,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Some(after) = after {
            let _ = after.await;
        }
        let result = match commands
            .list_workspace_sessions(request.scope().workspace_filter())
            .await
        {
            Ok(sessions) => ListingOrAttach::Listed { request, sessions },
            Err(error) => ListingOrAttach::ListingFailed {
                request,
                error: session_listing_failure_reason(&error),
            },
        };
        let _ = arrivals.send(Arrival::Picker(result));
    })
}

/// Asks the Server `request` names for the Workspaces its Workspace Registry
/// lists, in its order, for the Workspace Picker.
pub(crate) fn spawn_workspace_listing(
    commands: SessionCommands,
    request: WorkspaceListRequest,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = match commands.list_workspaces().await {
            Ok(listing) => ListingOrAttach::WorkspacesListed { request, listing },
            Err(error) => ListingOrAttach::WorkspaceListingFailed {
                request,
                error: workspace_listing_failure_reason(&error),
            },
        };
        let _ = arrivals.send(Arrival::Picker(result));
    })
}

/// Attaches `reference`, reporting the `operation` that asked for it on both
/// the answer and the refusal so the runtime can tell the navigation the
/// reader is still waiting on from the one they left.
pub(crate) fn spawn_session_attach(
    commands: SessionCommands,
    reference: SessionReference,
    operation: AttachOperationId,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let session_id = reference.session_id;
        let result = async {
            let mut subscription = commands.attach_session(session_id).await?;
            let event = subscription
                .next()
                .await
                .ok_or_else(|| anyhow!("target session subscription ended before hydration"))??;
            let SessionEvent::Snapshot(snapshot) = event else {
                return Err(anyhow!("target session updated before hydration"));
            };
            Ok::<_, anyhow::Error>(ListingOrAttach::Attached {
                reference: reference.clone(),
                operation,
                snapshot,
                subscription,
            })
        }
        .await
        .unwrap_or_else(|error| ListingOrAttach::AttachFailed {
            reference: reference.clone(),
            operation,
            failure: AttachFailure {
                error: arrivals.said(&reference.origin, &error),
                // The Server says it holds no Session by this id.
                session_not_found: error
                    .chain()
                    .filter_map(|cause| cause.downcast_ref::<SessionStreamError>())
                    .any(|cause| cause.deleted_session().is_some()),
                // The Remote could not be reached to open the Session stream,
                // so the model waits for that Remote to answer again instead
                // of failing to open.
                remote_unreachable: reference.origin.remote_name().is_some()
                    && error
                        .chain()
                        .filter_map(|cause| cause.downcast_ref::<SessionStreamError>())
                        .any(SessionStreamError::is_recoverable),
            },
        });
        let _ = arrivals.send(Arrival::Picker(result));
    })
}

/// What the model asks of an open Session that answers with how it went.
pub(crate) enum SessionOperation {
    PromotePrompt {
        session_id: SessionId,
        prompt_id: PromptId,
    },
    CancelPrompt {
        session_id: SessionId,
        prompt_id: PromptId,
    },
    InterruptSession {
        session_id: SessionId,
    },
    CompactSession {
        session_id: SessionId,
        request: CompactSessionRequest,
    },
    MoveSession {
        session_id: SessionId,
        request: MoveSessionRequest,
    },
    /// Set a Session aside, or bring it back: what succeeded reaches every
    /// Client on the Session catalog.
    SettleSession {
        session_id: SessionId,
        settled: bool,
    },
    SubmitDecision {
        session_id: SessionId,
        id: ApprovalId,
        decision: Decision,
    },
    SubmitQuestionnaire {
        session_id: SessionId,
        id: QuestionnaireId,
        submission: QuestionnaireSubmission,
    },
}

impl SessionOperation {
    async fn run(
        self,
        commands: SessionCommands,
        session: SessionReference,
        arrivals: &Arrivals,
    ) -> SubmissionResult {
        match self {
            Self::PromotePrompt {
                session_id,
                prompt_id,
            } => promotion_result(
                arrivals,
                session,
                commands
                    .promote_prompt(session_id, prompt_id)
                    .await
                    .map(|_| ()),
            ),
            Self::CancelPrompt {
                session_id,
                prompt_id,
            } => match commands.cancel_prompt(session_id, prompt_id).await {
                Ok(_) => SubmissionResult::OperationSucceeded,
                Err(error) => SubmissionResult::PromptCancelFailed {
                    error: arrivals.said_of(&session, &error),
                    session,
                    prompt_id,
                },
            },
            Self::InterruptSession { session_id } => interrupt_result(
                arrivals,
                session,
                commands.interrupt_session(session_id).await,
            ),
            Self::CompactSession {
                session_id,
                request,
            } => match commands.compact_session(session_id, request).await {
                Ok(()) => SubmissionResult::OperationSucceeded,
                Err(error) => SubmissionResult::OperationFailed {
                    error: arrivals
                        .refusals
                        .not_allowed(&session.origin, Some(&session), &error)
                        .unwrap_or_else(|| compaction_refusal(&error)),
                    asked_from: None,
                },
            },
            // A refusal is said in the Server's own words.
            Self::MoveSession {
                session_id,
                request,
            } => match commands.move_session(session_id, &request).await {
                Ok(outcome) => SubmissionResult::SessionMoved {
                    session,
                    outcome: Box::new(outcome),
                },
                Err(error) => SubmissionResult::SessionMoveFailed {
                    error: arrivals.said_of(&session, &error),
                    session,
                },
            },
            // Settled, the Client that asked it leaves the Session where its main view is on it, open or on its way;
            // brought back, nothing moves but the row, which the catalog carries to every Client.
            Self::SettleSession {
                session_id,
                settled,
            } => match commands.settle_session(session_id, settled).await {
                Ok(_) if settled => SubmissionResult::SessionSettled(session),
                result => operation_result(arrivals, session, result.map(|_| ())),
            },
            Self::SubmitDecision {
                session_id,
                id,
                decision,
            } => {
                let delivery = commands.submit_decision(session_id, id, decision).await;
                // The request can fail after server arbitration. Read the
                // authoritative lifecycle before enabling a retry so a stale
                // local Pending snapshot never resends a Decision.
                let snapshot = commands.read_session(session_id).await.ok().map(Box::new);
                let outcome = snapshot.as_ref().and_then(|snapshot| {
                    snapshot
                        .activities
                        .iter()
                        .rev()
                        .find_map(|activity| match activity {
                            Activity::Approval {
                                approval, outcome, ..
                            } if approval.id == id => Some(*outcome),
                            _ => None,
                        })
                });
                let error = match outcome {
                    Some(ApprovalOutcome::Decided) => delivery
                        .err()
                        .map(|error| arrivals.said_of(&session, &error)),
                    Some(ApprovalOutcome::DeliveryUncertain) => Some(
                        "Provider delivery is uncertain. This decision will not be resent.".into(),
                    ),
                    Some(ApprovalOutcome::SubmissionRejected) => {
                        Some("Decision was not delivered. Review and retry.".into())
                    }
                    Some(ApprovalOutcome::Withdrawn) => {
                        Some("Approval was already resolved and is no longer available.".into())
                    }
                    _ if snapshot.is_none() => Some(
                        "Decision status is unconfirmed. Reconnect to check before retrying."
                            .into(),
                    ),
                    _ => delivery
                        .err()
                        .map(|error| arrivals.said_of(&session, &error)),
                };
                SubmissionResult::ApprovalReconciled {
                    session,
                    id,
                    snapshot,
                    error,
                }
            }
            Self::SubmitQuestionnaire {
                session_id,
                id,
                submission,
            } => {
                let delivery = commands
                    .submit_questionnaire(session_id, id, submission)
                    .await;
                // A failed acknowledgement says nothing about Provider delivery.
                // Read server arbitration before permitting an explicit retry;
                // never resend.
                let snapshot = commands.read_session(session_id).await.ok().map(Box::new);
                let outcome = snapshot.as_ref().and_then(|snapshot| {
                    snapshot
                        .activities
                        .iter()
                        .rev()
                        .find_map(|activity| match activity {
                            Activity::Questionnaire {
                                questionnaire,
                                outcome,
                                ..
                            } if questionnaire.id == id => Some(*outcome),
                            _ => None,
                        })
                });
                let error = match outcome {
                    Some(QuestionnaireOutcome::Answered | QuestionnaireOutcome::Declined) => None,
                    Some(QuestionnaireOutcome::DeliveryUncertain) => Some(
                        "Provider delivery is uncertain. This answer will not be resent.".into(),
                    ),
                    Some(QuestionnaireOutcome::SubmissionRejected) => {
                        Some("Answer was not delivered. Review your draft and retry.".into())
                    }
                    _ if snapshot.is_none() => Some(
                        "Submission status is unconfirmed. Reconnect to check before retrying."
                            .into(),
                    ),
                    _ => delivery
                        .err()
                        .map(|error| arrivals.said_of(&session, &error)),
                };
                SubmissionResult::QuestionnaireReconciled {
                    session,
                    id,
                    snapshot,
                    error,
                }
            }
        }
    }
}

/// Why the server would not compact a Session, in the client's own words for
/// each refusal it types, and in the server's for anything else.
pub(crate) fn compaction_refusal(error: &anyhow::Error) -> String {
    let Some(refusal) = error.downcast_ref::<SessionError>() else {
        return error.to_string();
    };
    match refusal.code {
        SessionErrorCode::WorkingSession => {
            "The session is still working; compact it once it is idle".to_owned()
        }
        SessionErrorCode::PendingIntervention => {
            "The session is waiting on you; answer its approval or questionnaire before compacting"
                .to_owned()
        }
        SessionErrorCode::SubagentSession => {
            "A subagent's context is compacted only when its provider chooses to".to_owned()
        }
        SessionErrorCode::CompactionUnsupported => {
            compaction_refusal_text(ManualCompactionRefusal::Unsupported, None)
        }
        SessionErrorCode::CompactionInstructionsUnsupported => {
            compaction_refusal_text(ManualCompactionRefusal::InstructionsUnsupported, None)
        }
        _ => refusal.message.clone(),
    }
}

/// What an interrupt came to: finding nothing left to stop is no failure, the
/// work having ended on its own, or the Move it would have let go having applied
/// meanwhile, between the reader asking and the Server hearing.
pub(crate) fn interrupt_result(
    arrivals: &Arrivals,
    session: SessionReference,
    result: anyhow::Result<()>,
) -> SubmissionResult {
    let nothing_left = result.as_ref().is_err_and(|error| {
        error
            .downcast_ref::<SessionError>()
            .is_some_and(|refusal| refusal.code == SessionErrorCode::NothingToInterrupt)
    });
    if nothing_left {
        return SubmissionResult::OperationSucceeded;
    }
    operation_result(arrivals, session, result)
}

/// What a promotion to steer came to: a refusal leaves the Prompt queued, and
/// the composer line says why in the words `shaman_client_model::promotion`
/// gives it.
fn promotion_result(
    arrivals: &Arrivals,
    session: SessionReference,
    result: anyhow::Result<()>,
) -> SubmissionResult {
    operation_result(
        arrivals,
        session,
        result.map_err(|error| match error.downcast_ref::<SessionError>() {
            Some(refusal) if peer_refusal(&error).is_none() => anyhow!(
                shaman_client_model::promotion::promotion_refusal_text(refusal)
            ),
            _ => error,
        }),
    )
}

fn operation_result(
    arrivals: &Arrivals,
    session: SessionReference,
    result: anyhow::Result<()>,
) -> SubmissionResult {
    match result {
        Ok(()) => SubmissionResult::OperationSucceeded,
        Err(error) => SubmissionResult::OperationFailed {
            error: arrivals.said_of(&session, &error),
            asked_from: None,
        },
    }
}

pub(crate) fn spawn_session_operation(
    commands: SessionCommands,
    session: SessionReference,
    asked_from: Option<SessionReference>,
    operation: SessionOperation,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = match operation.run(commands, session, &arrivals).await {
            SubmissionResult::OperationFailed { error, .. } => {
                SubmissionResult::OperationFailed { asked_from, error }
            }
            result => result,
        };
        let _ = arrivals.send(Arrival::Submission(result));
    });
}

/// Reports a root Session open without coupling navigation to the request's
/// answer. The catalog stream carries the authoritative Viewed moment back to
/// every client, including this one; a transient reporting failure must not
/// cancel an attach that can still succeed.
pub(crate) fn spawn_session_view(commands: SessionCommands, session: SessionReference) {
    tokio::spawn(async move {
        // A Remote that lets this side only read keeps its own account of what
        // was Viewed.
        if let Err(error) = commands
            .view_session(
                session.session_id,
                ViewSessionRequest {
                    operation_id: ViewSessionOperationId::new(),
                },
            )
            .await
            && peer_refusal(&error).is_none()
        {
            tracing::warn!(
                session_id = %session.session_id,
                origin = ?session.origin,
                "could not report session viewed: {error}"
            );
        }
    });
}

pub(crate) fn spawn_session_subscription(
    commands: SessionCommands,
    reference: SessionReference,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let session_id = reference.session_id;
        let (initial_backoff, max_backoff) = commands.recovery_backoff();
        let mut backoff = RecoveryBackoff::new(initial_backoff, max_backoff);
        let mut parking = Parking::default();
        loop {
            if arrivals.is_closed() {
                return;
            }
            match commands.subscribe_session(session_id).await {
                Ok(subscription) => {
                    let _ = arrivals.send(Arrival::Connected {
                        reference,
                        subscription,
                    });
                    return;
                }
                Err(error) => {
                    let failed = error.downcast_ref::<SessionStreamError>();
                    if failed.is_some_and(|error| {
                        error.remote_status().is_some() || error.is_remote_removed()
                    }) {
                        return;
                    }
                    // Asked nothing more until its Remote lets the Session be
                    // read.
                    if let Some(refusal) = failed.and_then(SessionStreamError::forbidden) {
                        parking
                            .wait(commands.allowed_again(refusal.required), &mut backoff)
                            .await;
                        continue;
                    }
                    parking.allowed();
                    tokio::time::sleep(backoff.next()).await;
                }
            }
        }
    })
}

pub(crate) fn spawn_directory_listing(
    commands: SessionCommands,
    listing_id: DirectoryListingId,
    request: ListDirectoryRequest,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .list_directory(request)
            .await
            .map_err(|error| error.to_string());
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::DirectoryListed {
            listing_id,
            result,
        }));
    });
}

/// Has the Client's own Server keep its software-backed identity key's Notice
/// dismissed as `dismissal` says, logging a failure: nothing waits on it.
pub(crate) fn spawn_identity_notice_dismissal(
    administration: Administration,
    dismissal: shaman_protocol::IdentityNoticeDismissal,
) {
    tokio::spawn(async move {
        if let Err(error) = administration.dismiss_identity_notice(dismissal).await {
            tracing::warn!(
                error = %format!("{error:#}"),
                "could not keep the identity key notice dismissed"
            );
        }
    });
}

pub(crate) fn spawn_workspace_description_set(
    commands: SessionCommands,
    origin: Origin,
    workspace_id: WorkspaceId,
    path: PathBuf,
    description: String,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let arrival = match commands
            .set_workspace_description(&workspace_id, Some(&path), &description)
            .await
        {
            Ok(()) => Arrival::Answer(RuntimeEvent::WorkspaceDescriptionSaved {
                origin,
                workspace_id,
            }),
            Err(error) => Arrival::Submission(SubmissionResult::WorkspaceDescriptionSetFailed {
                error: arrivals.said(&origin, &error),
                origin,
                workspace_id,
            }),
        };
        let _ = arrivals.send(arrival);
    });
}

pub(crate) fn spawn_preview_checkout_removal(
    commands: SessionCommands,
    origin: Origin,
    request_id: CheckoutRemovalId,
    target: CheckoutRemovalTarget,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .preview_checkout_removal(target)
            .await
            .map(|preview| {
                Box::new(RemoveCheckoutResult {
                    preview,
                    removed: false,
                    error: None,
                })
            })
            .map_err(|error| arrivals.said(&origin, &error));
        let _ = arrivals.send(Arrival::Submission(SubmissionResult::CheckoutRemoval {
            origin,
            request_id,
            result,
        }));
    });
}

pub(crate) fn spawn_remove_checkout(
    commands: SessionCommands,
    origin: Origin,
    request_id: CheckoutRemovalId,
    request: RemoveCheckoutRequest,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .remove_checkout(request)
            .await
            .map(Box::new)
            .map_err(|error| arrivals.said(&origin, &error));
        let _ = arrivals.send(Arrival::Submission(SubmissionResult::CheckoutRemoval {
            origin,
            request_id,
            result,
        }));
    });
}

/// Asks the Server `request` names for its cached Model Catalog and then
/// refreshes it, reporting each stage as it arrives.
pub(crate) fn spawn_model_listing(
    commands: SessionCommands,
    request: ModelListRequest,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let listing_error = match commands.list_models().await {
            Ok(catalog) => {
                if arrivals
                    .send(Arrival::Picker(ListingOrAttach::ModelsListed {
                        request: request.clone(),
                        catalog,
                    }))
                    .is_err()
                {
                    return;
                }
                None
            }
            Err(error) => Some(error),
        };
        let result = match commands.refresh_models().await {
            Ok(catalog) => ListingOrAttach::ModelsRefreshed { request, catalog },
            Err(error) => ListingOrAttach::ModelListingFailed {
                error: arrivals.refusals.catalog_said(
                    request.origin(),
                    listing_error.as_ref(),
                    &error,
                ),
                request,
            },
        };
        let _ = arrivals.send(Arrival::Picker(result));
    })
}

/// Asks `session`'s Server to apply `request` as its Approval Posture.
pub(crate) fn spawn_approval_posture_update(
    commands: SessionCommands,
    session: SessionReference,
    request: UpdateApprovalPostureRequest,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let event = match commands
            .update_approval_posture(session.session_id, request)
            .await
        {
            Ok(_) => RuntimeEvent::ApprovalPostureUpdated { session },
            Err(error) => RuntimeEvent::ApprovalPostureUpdateFailed {
                error: arrivals.said(&session.origin, &error),
                session,
            },
        };
        let _ = arrivals.send(Arrival::Answer(event));
    });
}

/// Sends one Setting's typed edit to this Client's own Server, which owns the
/// Config Document, and brings back the effective Settings the edit left in
/// force.
pub(crate) fn spawn_setting_mutation(
    commands: Administration,
    request_id: u64,
    mutation: SettingMutation,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let event = match commands.mutate_setting(mutation).await {
            Ok(snapshot) => RuntimeEvent::SettingMutated {
                request_id,
                snapshot: Box::new(snapshot),
            },
            Err(error) => RuntimeEvent::SettingMutationFailed {
                request_id,
                error: error.to_string(),
            },
        };
        let _ = arrivals.send(Arrival::Answer(event));
    });
}

/// Asks `session`'s Origin whether it would derive a Title proposal for it.
/// An Origin that cannot answer offers none so manual renaming still works.
pub(crate) fn spawn_title_proposal_offer(
    commands: SessionCommands,
    session_id: SessionId,
    opening_id: u64,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let offered = commands
            .session_title_proposal_offered(session_id)
            .await
            .unwrap_or(false);
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::TitleProposalOffered {
            opening_id,
            offered,
        }));
    });
}

/// Asks `session`'s Origin for a derived Title proposal. Aborting the returned
/// [`JoinHandle`] abandons the request.
pub(crate) fn spawn_title_proposal(
    commands: SessionCommands,
    session: SessionReference,
    request_id: u64,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = commands
            .propose_session_title(session.session_id)
            .await
            .map_err(|error| arrivals.refusals.said_at_length(&session.origin, &error));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::TitleProposed {
            request_id,
            result,
        }));
    })
}

/// Sends a user-written Title to `session`'s Origin.
pub(crate) fn spawn_session_title_set(
    commands: SessionCommands,
    session: SessionReference,
    title: String,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let event = match commands.set_session_title(session.session_id, &title).await {
            Ok(_) => RuntimeEvent::SessionTitleSaved { session },
            Err(error) => RuntimeEvent::SessionTitleSetFailed {
                error: arrivals.said(&session.origin, &error),
                session,
            },
        };
        let _ = arrivals.send(Arrival::Answer(event));
    });
}

/// Deletes `session` on its Origin, preserving any typed [`SessionErrorCode`]
/// on refusal.
pub(crate) fn spawn_session_delete(
    commands: SessionCommands,
    session: SessionReference,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let event = match commands.delete_session(session.session_id).await {
            Ok(()) => RuntimeEvent::SessionDeleted { session },
            Err(error) => {
                let code = error.downcast_ref::<SessionError>().map(|e| e.code);
                RuntimeEvent::SessionDeletionFailed {
                    error: arrivals.said(&session.origin, &error),
                    session,
                    code,
                }
            }
        };
        let _ = arrivals.send(Arrival::Answer(event));
    });
}

/// Sets `session`'s Icon on its Origin.
pub(crate) fn spawn_session_icon_set(
    commands: SessionCommands,
    session: SessionReference,
    icon: String,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let event = match commands.set_session_icon(session.session_id, &icon).await {
            Ok(_) => RuntimeEvent::SessionIconSet { session },
            Err(error) => RuntimeEvent::SessionIconSetFailed {
                error: arrivals.said(&session.origin, &error),
                session,
            },
        };
        let _ = arrivals.send(Arrival::Answer(event));
    });
}

/// Sets `workspace_id`'s Icon on `origin`.
pub(crate) fn spawn_workspace_icon_set(
    commands: SessionCommands,
    origin: Origin,
    workspace_id: WorkspaceId,
    icon: String,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let event = match commands.set_workspace_icon(&workspace_id, &icon).await {
            Ok(()) => RuntimeEvent::WorkspaceIconSet {
                origin,
                workspace_id,
            },
            Err(error) => RuntimeEvent::WorkspaceIconSetFailed {
                error: arrivals.said(&origin, &error),
                origin,
                workspace_id,
            },
        };
        let _ = arrivals.send(Arrival::Answer(event));
    });
}

/// What a Session stream's failure says of its Remote's Pairing, where it
/// says the Remote failed for good.
pub(crate) fn remote_failure_from_session_error(
    error: &SessionStreamError,
) -> Option<ManagedEvent> {
    error
        .remote_status()
        .map(|status| ManagedEvent::RemoteFailed {
            status,
            message: error.to_string(),
        })
}

#[cfg(test)]
mod tests;

/// Carries out what the model asks of this machine's Server's updater, or of
/// its apply helper's journal beneath `updates`, answering on `arrivals`. A
/// rollback's Notice is claimed as the Client run `claimant`, again while it
/// is not heard, so a Server that could not answer at first is asked once it
/// can; an apply is begun as `apply_spawn` says.
pub(crate) fn spawn_update_ask(
    commands: Administration,
    local: SessionCommands,
    ask: shaman_client_model::update::UpdateAsk,
    claimant: uuid::Uuid,
    apply_spawn: crate::runtime::ApplySpawn,
    updates: Option<crate::runtime::UpdateFiles>,
    arrivals: Arrivals,
) {
    use shaman_client_model::update::{UpdateAnswer, UpdateAsk, working_titles};
    tokio::spawn(async move {
        let standing = |answer: Result<shaman_protocol::update::UpdateSnapshot>, ask: UpdateAsk| {
            match answer {
                Ok(snapshot) => UpdateAnswer::Standing {
                    ask,
                    snapshot: Box::new(snapshot),
                },
                Err(error) => UpdateAnswer::Refused {
                    ask,
                    message: error.to_string(),
                },
            }
        };
        let answer = match ask.clone() {
            UpdateAsk::Read => standing(commands.update().await, ask),
            UpdateAsk::Check => standing(commands.check_for_update().await, ask),
            UpdateAsk::Stage => standing(commands.stage_update().await, ask),
            UpdateAsk::Snooze(version) => standing(commands.snooze_update(version).await, ask),
            UpdateAsk::ReleaseNotes(target) => UpdateAnswer::ReleaseNotes {
                target,
                notes: commands
                    .update_release_notes()
                    .await
                    .map_err(|error| error.to_string()),
            },
            UpdateAsk::Apply => match commands
                .apply_update(shaman_protocol::update::ApplyUpdateRequest {
                    caller_spawn: apply_spawn == crate::runtime::ApplySpawn::ByClient,
                    gui_env: graphical_environment(),
                })
                .await
                .map_err(|error| error.to_string())
                .and_then(|applying| spawn_handed_helper(applying, spawn_detached_helper))
            {
                Ok(()) => UpdateAnswer::Applying,
                Err(message) => UpdateAnswer::Refused { ask, message },
            },
            UpdateAsk::ClaimRollback(notice) => {
                let mut backoff = RecoveryBackoff::new(
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_secs(5),
                );
                loop {
                    match commands.claim_rollback_notice(notice, claimant).await {
                        Ok(claimed) => break UpdateAnswer::RollbackClaimed { notice, claimed },
                        Err(error) => {
                            tracing::debug!("could not claim a rollback's notice: {error:#}");
                            tokio::time::sleep(backoff.next()).await;
                        }
                    }
                }
            }
            UpdateAsk::ReadLocalWork => {
                UpdateAnswer::LocalWork(local.list_sessions(None).await.ok().map(working_titles))
            }
            UpdateAsk::ReadJournal | UpdateAsk::PollJournal => {
                let Some(updates) = updates else {
                    return;
                };
                if ask == UpdateAsk::PollJournal {
                    tokio::time::sleep(updates.journal_poll).await;
                }
                let dir = updates.dir;
                let reading = tokio::task::spawn_blocking(move || read_journal(&dir))
                    .await
                    .unwrap_or_default();
                UpdateAnswer::Journal(Box::new(reading))
            }
        };
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Update(answer)));
    });
}

/// Carries out one ask of this Windows machine's local Server WSL2
/// administration routes (`GET /v1/wsl`, setup, cancel, consent, start,
/// pair-back, update, remove).
pub(crate) fn spawn_wsl_ask(
    commands: Administration,
    ask: shaman_client_model::wsl::WslAsk,
    arrivals: Arrivals,
) {
    use shaman_client_model::wsl::{WslAnswer, WslAsk};
    tokio::spawn(async move {
        let snap = |result: Result<shaman_protocol::wsl::WslSnapshot>, ask: WslAsk| match result {
            Ok(snapshot) => WslAnswer::Snapshot {
                ask,
                snapshot: Box::new(snapshot),
            },
            Err(error) => WslAnswer::Failed {
                ask,
                message: error.to_string(),
            },
        };
        let answer = match ask.clone() {
            WslAsk::Read { refresh } => snap(commands.wsl_status(refresh).await, ask),
            WslAsk::StartSetup(request) => match commands.wsl_start_setup(request).await {
                Ok(response) => WslAnswer::SetupStarted {
                    ask,
                    response: Box::new(response),
                },
                Err(error) => WslAnswer::Failed {
                    ask,
                    message: error.to_string(),
                },
            },
            WslAsk::CancelSetup { distro } => snap(commands.wsl_cancel_setup(&distro).await, ask),
            WslAsk::SubmitIdentityConsent { distro, decision } => snap(
                commands
                    .wsl_submit_identity_consent(&distro, decision)
                    .await,
                ask,
            ),
            WslAsk::StartDistro { distro } => snap(commands.wsl_start_distro(&distro).await, ask),
            WslAsk::PairBack { distro, request } => {
                match commands.wsl_pair_back(&distro, request).await {
                    Ok(response) => WslAnswer::PairedBack {
                        ask,
                        response: Box::new(response),
                    },
                    Err(error) => WslAnswer::Failed {
                        ask,
                        message: error.to_string(),
                    },
                }
            }
            WslAsk::UpdateDistro { distro, request } => {
                match commands.wsl_update_distro(&distro, request).await {
                    Ok(response) => WslAnswer::Updated {
                        ask,
                        response: Box::new(response),
                    },
                    Err(error) => WslAnswer::Failed {
                        ask,
                        message: error.to_string(),
                    },
                }
            }
            WslAsk::RemoveDistro { distro } => snap(commands.wsl_remove_distro(&distro).await, ask),
        };
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Wsl(answer)));
    });
}

/// Carries out one ask of a Forge: this machine's local Server's administration
/// of its Forge Hosts (`/v1/forge/hosts/...`), or the redacted `GET
/// /v1/forge/status` of the Server `commands` reach — the one the ask's Origin
/// names. A token an ask carries is wiped once sent, and no answer carries it
/// back.
pub(crate) fn spawn_forge_ask(
    administration: Administration,
    commands: SessionCommands,
    ask: shaman_client_model::integrations::ForgeAsk,
    arrivals: Arrivals,
) {
    use shaman_client_model::integrations::{ForgeAnswer, ForgeAsk, HostAct, Removal, TokenText};
    use shaman_protocol::ForgeTokenRequest;
    use zeroize::Zeroizing;
    let request = |token: &TokenText| {
        Zeroizing::new(ForgeTokenRequest {
            token: token.expose().to_owned(),
        })
    };
    tokio::spawn(async move {
        let answer = match ask {
            ForgeAsk::Administration => ForgeAnswer::Administration(
                administration
                    .forge_hosts()
                    .await
                    .map(Box::new)
                    .map_err(forge_failure),
            ),
            ForgeAsk::Recheck { host } => ForgeAnswer::Host {
                result: administration
                    .forge_recheck_host(&host)
                    .await
                    .map(Box::new)
                    .map_err(forge_failure),
                host,
                act: HostAct::Recheck,
            },
            ForgeAsk::PutHost { host, config } => ForgeAnswer::Host {
                result: administration
                    .forge_put_host(&host, &config)
                    .await
                    .map(Box::new)
                    .map_err(forge_failure),
                host,
                act: HostAct::Put,
            },
            ForgeAsk::SaveToken { host, token } => ForgeAnswer::Host {
                result: administration
                    .forge_save_token(&host, &request(&token))
                    .await
                    .map(Box::new)
                    .map_err(forge_failure),
                host,
                act: HostAct::SaveToken,
            },
            ForgeAsk::CheckToken { host, token, check } => ForgeAnswer::TokenChecked {
                result: administration
                    .forge_check_token(&host, &request(&token))
                    .await
                    .map_err(forge_failure),
                host,
                check,
            },
            ForgeAsk::RemoveHost { host } => ForgeAnswer::Removed {
                result: administration
                    .forge_remove_host(&host)
                    .await
                    .map_err(forge_failure),
                host,
                removal: Removal::Host,
            },
            ForgeAsk::RemoveToken { host } => ForgeAnswer::Removed {
                result: administration
                    .forge_remove_token(&host)
                    .await
                    .map_err(forge_failure),
                host,
                removal: Removal::Token,
            },
            ForgeAsk::Status { origin } => ForgeAnswer::Status {
                result: commands.forge_status().await.map_err(forge_failure),
                origin,
            },
        };
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Forge(answer)));
    });
}

/// Fetches an image a Forge serves through the Server `commands` reach,
/// answering with its bytes or with why there are none, which is the Log's
/// to record and no Notice's (ADR 0038). The Log is told only what the
/// Server said, which names no URL: one may hold a signature enough to fetch
/// the image by, and what a transport says of its request may quote it.
pub(crate) fn spawn_forge_media(
    commands: SessionCommands,
    request: ForgeMediaRequest,
    query: shaman_protocol::ForgeMediaQuery,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = match commands.forge_media(&query).await {
            Ok((_, bytes)) => Ok(ForgeMediaBytes(bytes.into())),
            Err(error) => {
                let refusal = error.downcast_ref::<SessionError>();
                tracing::warn!(
                    "could not fetch a forge image: {}",
                    refusal.map_or("its server didn't answer with it", |refusal| &refusal
                        .message)
                );
                Err(match refusal {
                    Some(refusal) if refusal.code == SessionErrorCode::ForgeMediaRefused => {
                        ForgeMediaFailure::Refused
                    }
                    Some(refusal) => refusal
                        .forge
                        .as_deref()
                        .copied()
                        .map_or(ForgeMediaFailure::Unanswered, ForgeMediaFailure::Forge),
                    None => ForgeMediaFailure::Unanswered,
                })
            }
        };
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::ForgeMediaFetched {
            request,
            result,
        }));
    })
}

fn classify_visual_fetch_error(error: &anyhow::Error) -> VisualStillFailure {
    if error.downcast_ref::<PayloadTooLarge>().is_some() {
        return VisualStillFailure::TooLarge;
    }
    match error.downcast_ref::<SessionError>() {
        Some(refusal)
            if matches!(
                refusal.code,
                SessionErrorCode::VisualNotFound | SessionErrorCode::SessionNotFound
            ) =>
        {
            VisualStillFailure::NotFound
        }
        Some(refusal) if refusal.code == SessionErrorCode::VisualTooLarge => {
            VisualStillFailure::TooLarge
        }
        Some(refusal)
            if matches!(
                refusal.code,
                SessionErrorCode::PairingConnectionFailed
                    | SessionErrorCode::PairingOutcomeUnknown
                    | SessionErrorCode::ServerUnreachable
            ) =>
        {
            VisualStillFailure::Unanswered
        }
        Some(refusal) => VisualStillFailure::Refused(refusal.message.clone()),
        None => VisualStillFailure::Unanswered,
    }
}

/// Fetches the captured still preview bytes for one published visual owned by
/// `session_id` through `commands`.
pub(crate) fn spawn_visual_still(
    commands: SessionCommands,
    request: VisualStillRequest,
    session_id: SessionId,
    visual_id: shaman_protocol::VisualId,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = match commands.fetch_visual_still(session_id, &visual_id).await {
            Ok((_, bytes)) => Ok(VisualStillBytes(bytes.into())),
            Err(error) => {
                let refusal = error.downcast_ref::<SessionError>();
                tracing::warn!(
                    %session_id,
                    %visual_id,
                    "could not fetch published visual still: {}",
                    refusal.map_or("its server didn't answer with it", |refusal| &refusal.message)
                );
                Err(classify_visual_fetch_error(&error))
            }
        };
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::VisualStillFetched {
            request,
            result,
        }));
    })
}

/// Fetches the immutable HTML document and all bound captured assets for one
/// published visual owned by `session_id` through `commands`.
pub(crate) fn spawn_visual_document(
    commands: SessionCommands,
    request: VisualDocumentRequest,
    session_id: SessionId,
    visual_id: shaman_protocol::VisualId,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = async {
            let summary = commands
                .fetch_visual_summary(session_id, &visual_id)
                .await
                .map_err(|error| {
                    tracing::warn!(
                        %session_id,
                        %visual_id,
                        "could not fetch published visual summary: {error}"
                    );
                    classify_visual_fetch_error(&error)
                })?;
            let (_, html) = commands
                .fetch_visual_document(session_id, &visual_id)
                .await
                .map_err(|error| {
                    tracing::warn!(
                        %session_id,
                        %visual_id,
                        "could not fetch published visual document: {error}"
                    );
                    classify_visual_fetch_error(&error)
                })?;

            let mut fetched_by_hash: std::collections::HashMap<
                String,
                (String, std::sync::Arc<[u8]>),
            > = std::collections::HashMap::new();
            let mut assets = Vec::with_capacity(summary.assets.len());
            for binding in summary.assets {
                let (mime_type, bytes) =
                    if let Some(existing) = fetched_by_hash.get(&binding.content_hash) {
                        existing.clone()
                    } else {
                        let (content_type, raw) = commands
                            .fetch_visual_asset(session_id, &visual_id, &binding.content_hash)
                            .await
                            .map_err(|error| {
                                tracing::warn!(
                                    %session_id,
                                    %visual_id,
                                    content_hash = %binding.content_hash,
                                    "could not fetch published visual asset: {error}"
                                );
                                classify_visual_fetch_error(&error)
                            })?;
                        let mime = if binding.mime_type.is_empty() {
                            content_type
                        } else {
                            binding.mime_type.clone()
                        };
                        let arc: std::sync::Arc<[u8]> = raw.into();
                        fetched_by_hash
                            .insert(binding.content_hash.clone(), (mime.clone(), arc.clone()));
                        (mime, arc)
                    };
                assets.push(VisualCapturedAsset {
                    key: binding.key,
                    content_hash: binding.content_hash,
                    mime_type,
                    bytes,
                });
            }

            Ok(VisualDocumentBundle {
                html: html.into(),
                assets: assets.into(),
            })
        }
        .await;
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::VisualDocumentFetched {
            request,
            result,
        }));
    })
}

/// Fetches a standalone offline HTML export for one published visual owned by
/// `session_id` through `commands`.
pub(crate) fn spawn_visual_export(
    commands: SessionCommands,
    request: VisualExportRequest,
    session_id: SessionId,
    visual_id: shaman_protocol::VisualId,
    arrivals: Arrivals,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let result = match commands.fetch_visual_export(session_id, &visual_id).await {
            Ok((_, bytes)) => Ok(VisualExportBytes(bytes.into())),
            Err(error) => {
                let refusal = error.downcast_ref::<SessionError>();
                tracing::warn!(
                    %session_id,
                    %visual_id,
                    "could not fetch standalone visual HTML export: {}",
                    refusal.map_or("its server didn't answer with it", |refusal| &refusal.message)
                );
                Err(if error.downcast_ref::<PayloadTooLarge>().is_some() {
                    VisualExportFailure::TooLarge
                } else {
                    match refusal {
                        Some(refusal)
                            if matches!(
                                refusal.code,
                                SessionErrorCode::VisualNotFound
                                    | SessionErrorCode::SessionNotFound
                            ) =>
                        {
                            VisualExportFailure::NotFound
                        }
                        Some(refusal) if refusal.code == SessionErrorCode::VisualTooLarge => {
                            VisualExportFailure::TooLarge
                        }
                        Some(refusal)
                            if matches!(
                                refusal.code,
                                SessionErrorCode::PairingConnectionFailed
                                    | SessionErrorCode::PairingOutcomeUnknown
                                    | SessionErrorCode::ServerUnreachable
                            ) =>
                        {
                            VisualExportFailure::Unanswered
                        }
                        Some(refusal) => VisualExportFailure::Refused(refusal.message.clone()),
                        None => VisualExportFailure::Unanswered,
                    }
                })
            }
        };
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::VisualExportFetched {
            request,
            result,
        }));
    })
}
/// `error` as a Forge ask failed: the kind the Forge said, where the Server
/// answered with one, beside its words.
pub(crate) fn forge_failure(error: anyhow::Error) -> ForgeFailure {
    let kind = error
        .downcast_ref::<SessionError>()
        .and_then(|refusal| refusal.forge.as_deref().copied());
    let message = match error.downcast_ref::<SessionError>() {
        Some(refusal) => refusal.message.clone(),
        None => format!("{error:#}"),
    };
    ForgeFailure::new(kind, message)
}

/// Carries out one ask of the Issues browser on the Server `commands` reach:
/// a Remote's through its Pairing, as any Peer may ask it. Each ask is
/// carried out apart, so one Server slow to answer holds back no other's.
pub(crate) fn spawn_issues_ask(
    administration: Administration,
    commands: SessionCommands,
    ask: shaman_client_model::issues::IssuesAsk,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = match (&ask.request, ask.origin.remote_name()) {
            // What a Remote speaks is this machine's Server's to find out.
            (shaman_client_model::issues::IssuesRequest::Speaks, Some(remote)) => {
                administration.probe_remote(remote).await.map(|health| {
                    shaman_client_model::issues::IssuesResponse::Speaks(health.protocol_version)
                })
            }
            _ => carry_out_issues_request(&commands, ask.request).await,
        }
        .map_err(issue_failure);
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::Issues(Box::new(
            shaman_client_model::issues::IssuesAnswer { id: ask.id, result },
        ))));
    });
}

/// Reads how the pull requests `ask` names stand, of the Server `commands`
/// reach, which keeps what its Forge last said and says when that lapses.
pub(crate) fn spawn_pull_request_statuses(
    commands: SessionCommands,
    ask: shaman_client_model::pull_request_statuses::PullRequestStatusesAsk,
    arrivals: Arrivals,
) {
    tokio::spawn(async move {
        let result = commands
            .pull_request_statuses(&shaman_protocol::PullRequestStatusesRequest {
                pull_requests: ask.pull_requests,
                include_checks: false,
            })
            .await
            .map_err(|error| format!("{error:#}"));
        let _ = arrivals.send(Arrival::Answer(RuntimeEvent::PullRequestStatuses(
            Box::new(
                shaman_client_model::pull_request_statuses::PullRequestStatusesAnswer {
                    id: ask.id,
                    result,
                },
            ),
        )));
    });
}

/// Carries out one ask of the work on pull requests on the Server `commands`
/// reach. A new composer search supersedes the previous one.
pub(crate) fn spawn_work_ask(
    commands: SessionCommands,
    ask: WorkAsk,
    arrivals: Arrivals,
    reference_search: &mut Option<tokio::task::AbortHandle>,
    reference_debounce: std::time::Duration,
) {
    let WorkAsk { id, request, .. } = ask;
    let answer = move |arrivals: &Arrivals, result| {
        arrivals
            .send(Arrival::Answer(RuntimeEvent::Work(Box::new(WorkAnswer {
                id,
                result,
            }))))
            .is_ok()
    };
    if let WorkRequest::FollowAction { action_id } = request {
        tokio::spawn(async move {
            let mut action = commands.follow_git_action(action_id);
            loop {
                let heard = tokio::select! {
                    // Nobody is left to tell: the action goes on without.
                    () = arrivals.closed() => return,
                    heard = action.next() => heard,
                };
                let Some(heard) = heard else {
                    return;
                };
                let result = heard
                    .map(|event| WorkResponse::ActionEvent(Box::new(event)))
                    .map_err(WorkFailure::said);
                if !answer(&arrivals, result) {
                    return;
                }
            }
        });
        return;
    }
    let searching = matches!(request, WorkRequest::References(_));
    if searching && let Some(previous) = reference_search.take() {
        previous.abort();
    }
    let task = tokio::spawn(async move {
        if searching {
            tokio::time::sleep(reference_debounce).await;
            if arrivals.is_closed() {
                return;
            }
        }
        let result = carry_out_work(&commands, request)
            .await
            .map_err(work_failure);
        answer(&arrivals, result);
    });
    if searching {
        *reference_search = Some(task.abort_handle());
    }
}

async fn carry_out_work(
    commands: &SessionCommands,
    request: WorkRequest,
) -> anyhow::Result<WorkResponse> {
    use {WorkRequest as Request, WorkResponse as Response};
    Ok(match request {
        Request::References(request) => {
            Response::References(commands.composer_references(&request).await?)
        }
        Request::WorkingTree { directory } => Response::WorkingTree(Box::new(
            commands
                .working_tree_status(&shaman_protocol::WorkingTreeStatusRequest { directory })
                .await?,
        )),
        Request::BranchPullRequest(request) => Response::BranchPullRequest(Box::new(
            commands.branch_pull_request_status(&request).await?,
        )),
        Request::Checks { pull_requests } => Response::Checks(
            commands
                .pull_request_statuses(&shaman_protocol::PullRequestStatusesRequest {
                    pull_requests,
                    include_checks: true,
                })
                .await?,
        ),
        Request::IssueStatuses(request) => {
            Response::IssueStatuses(commands.issue_statuses(&request).await?)
        }
        Request::IssueScopes => Response::IssueScopes(commands.issue_scopes().await?),
        Request::ResolveIssueUrl(url) => {
            Response::IssueUrl(Box::new(commands.resolve_issue_url(&url).await?))
        }
        Request::LinkIssue {
            session_id,
            request,
        } => Response::IssueLinks(commands.link_session_issue(session_id, &request).await?),
        Request::UnlinkIssue {
            session_id,
            request,
        } => Response::IssueLinks(commands.unlink_session_issue(session_id, &request).await?),
        Request::ResolvePullRequest(request) => {
            Response::PullRequest(Box::new(commands.resolve_pull_request(&request).await?))
        }
        Request::LinkPullRequest {
            session_id,
            request,
        } => Response::PullRequestLinks(commands.link_pull_request(session_id, &request).await?),
        Request::UnlinkPullRequest {
            session_id,
            request,
        } => Response::PullRequestLinks(commands.unlink_pull_request(session_id, &request).await?),
        Request::Watch {
            session_id,
            request,
        } => Response::Watched(Box::new(
            commands.watch_pull_request(session_id, &request).await?,
        )),
        Request::Unwatch {
            session_id,
            request,
        } => Response::PullRequestLinks(commands.unwatch_pull_request(session_id, &request).await?),
        Request::SessionWatches { session_id } => {
            Response::SessionWatches(commands.session_watches(session_id).await?)
        }
        Request::WatchWorkflowRun {
            session_id,
            request,
        } => Response::SessionWatches(commands.watch_workflow_run(session_id, &request).await?),
        Request::StopServerWatch {
            session_id,
            request,
        } => Response::SessionWatches(commands.stop_server_watch(session_id, &request).await?),
        Request::WriteCommitMessage(request) => {
            Response::CommitMessage(Box::new(commands.generate_commit_message(&request).await?))
        }
        Request::WritePullRequest(request) => Response::PullRequestDraft(Box::new(
            commands.generate_pull_request_draft(&request).await?,
        )),
        Request::BeginAction(request) => {
            Response::ActionBegun(commands.begin_git_action(&request).await?)
        }
        Request::FollowAction { .. } => {
            anyhow::bail!("a git action is followed, and not asked for once")
        }
        Request::CancelAction { action_id } => {
            commands.cancel_git_action(action_id).await?;
            Response::ActionCancelled
        }
        Request::Worktrees(request) => {
            Response::Worktrees(Box::new(commands.resolve_workspace(request).await?))
        }
        Request::CheckOut(request) => {
            Response::CheckedOut(Box::new(commands.check_out_pull_request(&request).await?))
        }
    })
}

/// `error` as an ask of the work on pull requests failed: each kind the
/// Server said, beside its words, and whether any Server answered at all.
fn work_failure(error: anyhow::Error) -> WorkFailure {
    let Some(refusal) = error.downcast_ref::<SessionError>() else {
        return WorkFailure {
            unanswered: true,
            ..WorkFailure::said(format!("{error:#}"))
        };
    };
    WorkFailure {
        forge: refusal.forge.as_deref().copied(),
        issue: refusal.issue.as_deref().cloned(),
        git: refusal.git_action.clone(),
        // A Remote lost on the way may have done what it was asked.
        unanswered: refusal.code == SessionErrorCode::PairingConnectionFailed,
        ..WorkFailure::said(&refusal.message)
    }
}

async fn carry_out_issues_request(
    commands: &SessionCommands,
    request: shaman_client_model::issues::IssuesRequest,
) -> anyhow::Result<shaman_client_model::issues::IssuesResponse> {
    use shaman_client_model::issues::{IssuesRequest as Request, IssuesResponse as Response};
    Ok(match request {
        Request::Speaks => Response::Speaks(Some(shaman_protocol::PROTOCOL_VERSION)),
        Request::Scopes => Response::Scopes(commands.issue_scopes().await?),
        Request::Workspaces => Response::Workspaces(commands.list_workspaces().await?.workspaces),
        Request::Sessions => Response::Sessions(
            commands
                .list_sessions(None)
                .await?
                .into_iter()
                .filter_map(|item| match item {
                    shaman_protocol::SessionListItem::Readable(summary) => Some(*summary),
                    shaman_protocol::SessionListItem::Unreadable(_) => None,
                })
                .collect(),
        ),
        Request::List(request) => Response::List(commands.list_issues(&request).await?),
        Request::ResolveUrl(url) => Response::ResolvedUrl(commands.resolve_issue_url(&url).await?),
        Request::Detail(request) => {
            Response::Detail(Box::new(commands.issue_detail(&request).await?))
        }
        Request::OlderComments(request) => {
            Response::OlderComments(commands.issue_comments(&request).await?)
        }
        Request::LinkedSessions(request) => {
            Response::LinkedSessions(commands.issue_linked_sessions(&request).await?)
        }
        Request::Candidates(request) => {
            Response::Candidates(commands.issue_candidates(&request).await?)
        }
        Request::Templates(request) => {
            Response::Templates(commands.issue_templates(&request).await?)
        }
        Request::Create(request) => {
            Response::Detail(Box::new(commands.create_issue(&request).await?))
        }
        Request::Update(request) => {
            Response::Detail(Box::new(commands.update_issue(&request).await?))
        }
        Request::SetState(request) => {
            Response::Detail(Box::new(commands.set_issue_state(&request).await?))
        }
        Request::Comment(request) => {
            Response::Comment(Box::new(commands.comment_on_issue(&request).await?))
        }
        Request::React(request) => Response::Reactions(commands.react_to_issue(&request).await?),
        Request::Link {
            session_id,
            request,
        } => Response::Links(commands.link_session_issue(session_id, &request).await?),
        Request::Unlink {
            session_id,
            request,
        } => Response::Links(commands.unlink_session_issue(session_id, &request).await?),
        Request::SavedViews => Response::SavedViews(commands.saved_views().await?),
        Request::AddView(input) => {
            Response::SavedView(Box::new(commands.add_saved_view(&input).await?))
        }
        Request::ReplaceView { view_id, input } => Response::SavedView(Box::new(
            commands.replace_saved_view(&view_id, &input).await?,
        )),
        Request::RemoveView { view_id } => {
            commands.remove_saved_view(&view_id).await?;
            Response::ViewRemoved
        }
    })
}

/// `error` as an ask of the Issues browser failed: the kind the Issue Tracker
/// said, where the Server answered with one, beside its words.
fn issue_failure(error: anyhow::Error) -> shaman_client_model::issues::IssueFailure {
    match error.downcast_ref::<SessionError>() {
        Some(refusal) => shaman_client_model::issues::IssueFailure::new(
            refusal.issue.as_deref().cloned(),
            refusal.message.clone(),
        ),
        None => shaman_client_model::issues::IssueFailure::new(None, format!("{error:#}")),
    }
}

/// Spawns, with `spawn`, the apply helper the Server handed this Client to spawn, where it handed one: it names the
/// helper and its handoff only where the Client asked to spawn it.
fn spawn_handed_helper(
    applying: shaman_protocol::update::ApplyUpdateResponse,
    spawn: impl FnOnce(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> std::result::Result<(), String> {
    let (Some(helper), Some(handoff)) = (applying.helper_exe, applying.handoff_path) else {
        return Ok(());
    };
    spawn(&helper, &handoff).map_err(|error| format!("the update could not be started: {error}"))
}

/// Spawns the apply helper `helper` over `handoff`, detached, reaping it on a thread of its own should it end while
/// this Client still runs.
fn spawn_detached_helper(
    helper: &std::path::Path,
    handoff: &std::path::Path,
) -> std::io::Result<()> {
    let mut child = shaman_managed_client::apply_helper::spawn(helper, handoff)?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The apply helper's journal beneath `updates`, and whether a helper runs.
fn read_journal(updates: &std::path::Path) -> shaman_client_model::update::JournalReading {
    shaman_client_model::update::JournalReading {
        journal: std::fs::read(updates.join(shaman_protocol::update::APPLY_JOURNAL_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()),
        helper_running: shaman_managed_client::update_leftovers::helper_running(updates),
    }
}

/// What the apply helper relaunches the desktop app into on Linux, where it
/// was open: this Client's graphical session, where it has one.
fn graphical_environment() -> std::collections::HashMap<String, String> {
    if !cfg!(target_os = "linux") {
        return std::collections::HashMap::new();
    }
    [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
    ]
    .into_iter()
    .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
    .collect()
}

#[cfg(test)]
mod update_tests {
    use super::{read_journal, spawn_handed_helper};
    use shaman_protocol::update::ApplyUpdateResponse;

    fn handed(helper: Option<std::path::PathBuf>) -> ApplyUpdateResponse {
        ApplyUpdateResponse {
            target_version: "0.6.0".to_owned(),
            handoff_path: helper
                .as_ref()
                .map(|_| std::path::PathBuf::from("handoff.json")),
            helper_exe: helper,
        }
    }

    #[test]
    fn a_helper_is_spawned_only_where_the_server_handed_one_and_a_spawn_that_fails_says_why() {
        let spawned = std::cell::RefCell::new(Vec::new());
        let record = |helper: &std::path::Path, handoff: &std::path::Path| {
            spawned
                .borrow_mut()
                .push((helper.to_owned(), handoff.to_owned()));
            Ok(())
        };
        assert_eq!(spawn_handed_helper(handed(None), record), Ok(()));
        assert!(
            spawned.borrow().is_empty(),
            "a Server that spawns the helper itself hands none"
        );
        let helper = std::path::PathBuf::from("Shaman.app/Contents/Helpers/shaman");
        assert_eq!(
            spawn_handed_helper(handed(Some(helper.clone())), record),
            Ok(())
        );
        assert_eq!(
            spawned.borrow().as_slice(),
            [(helper.clone(), std::path::PathBuf::from("handoff.json"))]
        );
        let refused = spawn_handed_helper(handed(Some(helper)), |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        })
        .unwrap_err();
        assert!(
            refused.starts_with("the update could not be started: "),
            "{refused}"
        );
    }

    #[test]
    fn a_helper_that_cannot_be_found_is_not_spawned() {
        let missing = tempfile::tempdir().unwrap().path().join("no-such-shaman");
        assert!(
            super::spawn_detached_helper(&missing, std::path::Path::new("handoff.json")).is_err()
        );
    }

    #[test]
    fn a_journal_is_read_whole_or_not_at_all_beside_whether_a_helper_runs() {
        let updates = tempfile::tempdir().unwrap();
        assert_eq!(read_journal(updates.path()), Default::default());
        let journal = updates
            .path()
            .join(shaman_protocol::update::APPLY_JOURNAL_FILE);
        std::fs::write(&journal, br#"{"from_version": "0.5"#).unwrap();
        assert_eq!(
            read_journal(updates.path()).journal,
            None,
            "a journal half written reads as none"
        );
        std::fs::write(
            &journal,
            br#"{"from_version":"0.5.3","target_version":"0.6.0","phase":"replacing","install_kind":"bare","started_at":0}"#,
        )
        .unwrap();
        let reading = read_journal(updates.path());
        assert_eq!(
            reading.journal.map(|journal| journal.phase),
            Some(shaman_protocol::update::ApplyPhase::Replacing)
        );
        assert!(!reading.helper_running, "a journal holds no lock");
    }
}

pub(crate) mod identity;
