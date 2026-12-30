//! One ACP Provider process for one Shaman Session, from its handshake to its goodbye.
//!
//! [`start`] launches the process in the Session's Execution Directory, agrees protocol 1 with
//! it, and opens the Provider's own session: a new one, or the one the Session's Resume State
//! names, resumed by `session/resume` where the Provider offers it and loaded by `session/load`
//! where it offers that instead. Replay of a restored conversation is suppressed by the
//! transport, so the Transcript Shaman already holds is never told twice. A Turn is one
//! `session/prompt`, ahead of which its Selection is applied to the session
//! ([`SelectionApplier`]), and which an interrupt asks to stop with `session/cancel` and ends the
//! process under if it will not. What the Provider asks permission for is met as the Session's
//! posture says, or raised as an Approval ([`PermissionRequests`]). A Session whose Provider can
//! carry it into a fresh process may be stopped while idle; one whose Provider cannot keeps its
//! process. What the Provider says of the session reaches the Transcript through its
//! [`Projection`], in the order it said it.
//!
//! [`probe`] is the catalog's own short session: launched in an empty directory of Shaman's, it
//! learns whether the Provider starts and lets Shaman in, and what it offers, then lets go.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex as StdMutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{broadcast, mpsc, watch},
    time::{Duration, timeout},
};

use super::{
    AcpProvider, AcpTimings, Availability,
    broker::{BrokerHold, BrokerStdio, NoteDelivery, mcp_servers},
    catalog::Surface,
    default_selection,
    elicitation::{ElicitationHandling, ElicitationRequests},
    estimate::CostEstimator,
    memory::SessionMemory,
    permission::{Handling, PermissionRequests, Reply},
    projection::{CarriedCost, Projection, SessionMark, TurnEnding, TurnOutcome},
    selection::{Belonging, ResumeKeeping, SelectionApplier},
    setup_failure, sign_in_fix,
    skills::SkillPlaces,
    transport::{AcpIncoming, AcpLaunch, AcpTransport, PendingReply, RequestKind, RpcFailure},
    wire::{
        AUTH_REQUIRED, AgentCapabilities, InitializeParams, InitializeResponse, METHOD_NOT_FOUND,
        McpServer, NewSessionParams, OutgoingContent, PROTOCOL_VERSION, PermissionOutcome,
        PromptParams, PromptResponse, RESOURCE_NOT_FOUND, RestoreSessionParams, SessionIdParams,
        SessionSetupResponse, SystemPrompt,
    },
};
use crate::{
    pricing::PricingRefresh,
    protocol::{
        AgentId, AgentIdentity, AgentSelection, ApprovalId, ApprovalPosture, Decision,
        ProviderUnavailability, QuestionnaireId, QuestionnaireSubmission,
    },
    provider::{
        ProviderAttachment, ProviderDecisionDelivery, ProviderError, ProviderEvent,
        ProviderEventStream, ProviderFuture, ProviderInterruption, ProviderModelDiscovery,
        ProviderPostureApplication, ProviderPrompt, ProviderQuestionnaireDelivery,
        ProviderResumeState, ProviderSession, ProviderSessionConnection, ProviderSessionRequest,
        ProviderSteerInput, ProviderTurnInput,
        harness::{ProcessGuard, ProcessRegistry},
    },
};

/// What Shaman keeps to carry a Session's conversation into the Provider's next process: the
/// Provider's own session, the directory it was opened in, whether the Provider could carry it
/// at all, which decides what that next process is asked, and the running total of its cost.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct AcpResumeState {
    pub(super) acp_session_id: String,
    /// ACP fixes a session's `cwd` as it opens, so a later process carries the session on only
    /// in the same directory: one asked to elsewhere is refused rather than told another `cwd`
    /// it may not honour. An ACP Provider declares no Move (ADR 0059), so nothing should ask.
    pub(super) cwd: String,
    pub(super) resumable: bool,
    /// The cost the Provider has reported over its session, where it has reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cost: Option<CarriedCost>,
    /// The Models and options the session last said it offers, none of them set to anything
    /// ([`Surface::recalled`]), for a process whose Provider says nothing of them as it resumes
    /// after the Server restarted: what the runtime keeps in memory is gone by then, and a Turn's
    /// Selection is applied only against what a session offers.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "super::wire::lenient"
    )]
    pub(super) surface: Option<Surface>,
}

/// What the catalog probe learned of a Provider: what it advertised, and what a session of its
/// says of its Models and their options.
pub(super) struct Probed {
    pub(super) capabilities: AgentCapabilities,
    pub(super) setup: SessionSetupResponse,
}

/// Launches the Provider in `directory`, an empty one of Shaman's own, agrees protocol 1 with it
/// and opens a session there, to learn that it can be started and signed in to at all and what
/// it offers; then deletes that session where the Provider offers that, else closes it, and stops
/// the process, answering only once it has exited — ended after its exit grace where it will not
/// — so nothing of it still holds `directory` open for the next probe to empty.
pub(super) async fn probe(
    provider: &AcpProvider,
    processes: ProcessRegistry,
    timings: AcpTimings,
    directory: &std::path::Path,
) -> Result<Probed, ProviderError> {
    let cwd = directory
        .to_str()
        .ok_or_else(|| {
            ProviderError::new(format!(
                "the directory Shaman asks {} in cannot be named to it",
                provider.display_name
            ))
        })?
        .to_owned();
    let AcpLaunch {
        transport,
        incoming: _incoming,
        process,
    } = AcpTransport::launch(&provider.harness(Some(directory.to_owned())), processes).await?;
    let probed = async {
        let agreed = handshake_unattended(&transport, provider, timings).await?;
        let setup = open(&transport, &agreed.sign_in, &cwd, &[], None, timings).await?;
        if let Some(session_id) = &setup.session_id {
            discard(&transport, &agreed.capabilities, session_id, timings.close).await;
        }
        Ok(Probed {
            capabilities: agreed.capabilities,
            setup,
        })
    }
    .await;
    process.begin_shutdown();
    transport.close().await;
    if let Err(error) = process.wait_until_stopped().await {
        tracing::debug!("ACP Provider probed did not stop in time: {error}");
        process.terminate();
        // Bounded as the wait before it was; a tree that outlasts even this is the
        // supervisor's to take down as it lets go of it.
        if let Err(error) = process.wait_until_stopped().await {
            tracing::warn!("ACP Provider probed outlived its forced end: {error}");
        }
    }
    probed
}

/// Asks the Provider to let go of a session of Shaman's own it has no further use for, by deleting
/// it where the Provider offers that, else closing it, answering within `bound` or not at all. A
/// Provider that does neither keeps the session, which is its own business.
pub(super) async fn discard(
    transport: &AcpTransport,
    capabilities: &AgentCapabilities,
    session_id: &str,
    bound: Duration,
) {
    let capabilities = &capabilities.session_capabilities;
    let method = if capabilities.delete.0 {
        "session/delete"
    } else if capabilities.close.0 {
        "session/close"
    } else {
        return;
    };
    if let Err(failure) = transport
        .request(method, &SessionIdParams { session_id }, Some(bound))
        .await
    {
        tracing::debug!("ACP Provider did not let go of a session of Shaman's own: {failure}");
    }
}

/// What a Provider agreed at the handshake: what it advertised, and what the user does to sign
/// in to it, should it ask.
pub(super) struct Agreed {
    pub(super) capabilities: AgentCapabilities,
    pub(super) sign_in: SignIn,
}

/// The Provider as a failure to open a session names it, and what fixes one it would not let
/// Shaman in to.
pub(super) struct SignIn {
    pub(super) name: Arc<str>,
    pub(super) fix: String,
}

/// Agrees protocol 1 with a launched Provider, advertising form elicitation for interactive
/// Sessions and answering what the Provider advertised.
pub(super) async fn handshake(
    transport: &AcpTransport,
    provider: &AcpProvider,
    timings: AcpTimings,
) -> Result<Agreed, ProviderError> {
    transport.enable_elicitations();
    handshake_with(transport, provider, &InitializeParams::shaman(), timings).await
}

/// Agrees protocol 1 with a launched Provider for an unattended Errand, offering no elicitation.
pub(super) async fn handshake_unattended(
    transport: &AcpTransport,
    provider: &AcpProvider,
    timings: AcpTimings,
) -> Result<Agreed, ProviderError> {
    handshake_with(
        transport,
        provider,
        &InitializeParams::unattended(),
        timings,
    )
    .await
}

async fn handshake_with(
    transport: &AcpTransport,
    provider: &AcpProvider,
    params: &InitializeParams,
    timings: AcpTimings,
) -> Result<Agreed, ProviderError> {
    let name = provider.display_name.as_str();
    let generic = SignIn {
        name: Arc::from(name),
        fix: sign_in_fix(name),
    };
    let answer = transport
        .request("initialize", params, Some(timings.initialize))
        .await
        .map_err(|failure| setup_failure(&generic, "start", failure))?;
    let response: InitializeResponse = serde_json::from_value(answer).map_err(|_| {
        ProviderError::new(format!(
            "{name} answered Shaman's handshake in a form it cannot read"
        ))
    })?;
    let Some(agreed) = response
        .protocol_version
        .as_ref()
        .and_then(serde_json::Value::as_i64)
    else {
        return Err(ProviderError::new(format!(
            "{name} answered Shaman's handshake without naming a protocol Shaman speaks"
        ))
        .mark_unavailable(
            ProviderUnavailability::IncompatibleVersion,
            format!("update {name}"),
        ));
    };
    let ours = i64::from(PROTOCOL_VERSION);
    if agreed == ours {
        return Ok(Agreed {
            capabilities: response.agent_capabilities,
            sign_in: SignIn {
                name: Arc::from(name),
                fix: provider.sign_in_guidance(&response.auth_methods),
            },
        });
    }
    // The side behind is the one to update, and the reader is told which in those words alone.
    let (direction, fix) = if agreed > ours {
        ("a newer", "update Shaman".to_owned())
    } else {
        ("an older", format!("update {name}"))
    };
    Err(ProviderError::new(format!(
        "{name} speaks {direction} protocol than this Shaman"
    ))
    .mark_unavailable(ProviderUnavailability::IncompatibleVersion, fix))
}

/// What starting one Session takes from its runtime.
pub(super) struct SessionStart {
    pub(super) provider: Arc<AcpProvider>,
    pub(super) processes: ProcessRegistry,
    pub(super) timings: AcpTimings,
    pub(super) stopping: Arc<AtomicBool>,
    pub(super) availability: Arc<Availability>,
    /// Where the runtime keeps whether the Provider takes images, as the handshake says.
    pub(super) image_attachments: Arc<AtomicBool>,
    /// What the runtime keeps of each Shaman Session across its processes.
    pub(super) memory: SessionMemory,
    /// Where what a session learns of its Models is taught.
    pub(super) learned: broadcast::Sender<ProviderModelDiscovery>,
    /// How a Provider reaching MCP servers only over stdio launches `__broker-stdio`, where it
    /// can be.
    pub(super) broker_stdio: Option<BrokerStdio>,
    /// Where the Skills a Prompt invokes are read from as its Turn begins.
    pub(super) skills: SkillPlaces,
    /// How a Cost the Provider does not report is estimated.
    pub(super) estimator: CostEstimator,
    pub(super) request: ProviderSessionRequest,
}

pub(super) async fn start(
    start: SessionStart,
) -> Result<(Arc<SessionCore>, ProviderSessionConnection), ProviderError> {
    let SessionStart {
        provider,
        processes,
        timings,
        stopping,
        availability,
        image_attachments,
        memory,
        learned,
        broker_stdio,
        skills,
        estimator,
        request,
    } = start;
    let name: Arc<str> = Arc::from(provider.display_name.as_str());
    let cwd = request
        .execution_directory
        .to_str()
        .ok_or_else(|| {
            ProviderError::new(format!("the execution directory cannot be named to {name}"))
        })?
        .to_owned();
    let stored = request
        .resume_state
        .map(|state| serde_json::from_value::<AcpResumeState>(state.into_payload()))
        .transpose()
        .map_err(|error| {
            ProviderError::new(format!(
                "what Shaman kept to resume {name} is invalid: {error}"
            ))
        })?;
    // A conversation the Provider could not carry into a fresh process is not asked after, and
    // never begun again blank under the Transcript it already has.
    if let Some(stored) = &stored
        && !stored.resumable
    {
        return Err(lost_conversation(&name));
    }
    if let Some(stored) = &stored
        && stored.cwd != cwd
    {
        return Err(ProviderError::new(format!(
            "{name} keeps a session in the directory it began in, {}, so Shaman cannot carry it \
             on in {cwd}; start a new session to work there",
            stored.cwd
        )));
    }

    let AcpLaunch {
        transport,
        incoming,
        process,
    } = AcpTransport::launch(
        &provider.harness(Some(request.execution_directory.clone())),
        processes,
    )
    .await?;
    let Agreed {
        capabilities,
        sign_in,
    } = handshake(&transport, &provider, timings).await?;
    let takes_images = capabilities.prompt_capabilities.image;
    // What the runtime declares follows the latest handshake. A Client reads it with the
    // catalog, which no runtime can ask to be published again, so one whose handshake differs
    // from the probe's is told at the next catalog read; until then this Session still refuses
    // a Prompt carrying an image it does not take, and sends one it does.
    image_attachments.store(takes_images, Ordering::Release);
    // Every open is handed the Broker afresh, with the token minted for this start.
    let servers = mcp_servers(
        request.broker.as_ref(),
        &capabilities.mcp_capabilities,
        broker_stdio.as_ref(),
        &name,
    );
    let broker = if servers.is_empty() {
        BrokerHold::NotHeld
    } else {
        BrokerHold::Held
    };
    let note = NoteDelivery::of(
        request
            .broker
            .as_ref()
            .filter(|_| broker == BrokerHold::Held),
        capabilities.session_capabilities.system_prompt.0,
        stored.is_some(),
    );
    let (acp_session_id, cost, stored_surface, setup) = match stored {
        Some(stored) => {
            let setup = restore(
                &transport,
                &sign_in,
                &capabilities,
                &RestoreSessionParams {
                    session_id: &stored.acp_session_id,
                    cwd: &cwd,
                    mcp_servers: &servers,
                    system_prompt: note.system_prompt(),
                },
                timings,
            )
            .await?;
            (stored.acp_session_id, stored.cost, stored.surface, setup)
        }
        None => {
            let setup = open(
                &transport,
                &sign_in,
                &cwd,
                &servers,
                note.system_prompt(),
                timings,
            )
            .await?;
            let session_id = setup.session_id.clone().unwrap_or_default();
            (session_id, None, None, setup)
        }
    };
    let applier = SelectionApplier::new(
        Belonging {
            provider: provider.id.clone(),
            name: name.clone(),
            acp_session_id: acp_session_id.clone(),
            session_id: request.session_id,
            memory: memory.clone(),
            learned,
            resume: Some(ResumeKeeping {
                incoming: transport.incoming(),
                stored: stored_surface,
            }),
        },
        Surface::from_setup(&setup),
    );
    {
        let applier = applier.clone();
        transport.observe_selection(Box::new(move |notification| applier.observe(notification)));
    }
    let selection = AgentSelection {
        model: applier
            .current_model()
            .unwrap_or_else(|| default_selection(&provider.id).model),
        ..default_selection(&provider.id)
    };
    let permissions = Arc::new(
        PermissionRequests::new(
            provider.id.clone(),
            request.session_id,
            request.execution_directory.clone(),
            request.approval_posture.as_ref(),
            memory,
        )
        .holding_broker(broker),
    );
    let elicitations = Arc::new(ElicitationRequests::new(acp_session_id.clone()));
    let resumable = capabilities.can_resume();
    let resume = AcpResumeState {
        acp_session_id: acp_session_id.clone(),
        cwd,
        resumable,
        cost,
        surface: applier.kept_for_resume(),
    };
    let resume_state = ProviderResumeState::new(
        serde_json::to_value(&resume).expect("ACP Resume State serializes"),
    );

    let (turn, _) = watch::channel(TurnSlot::default());
    let projection = Arc::new(StdMutex::new(
        Projection::new(
            name.clone(),
            provider.id.as_str(),
            resume,
            selection.clone(),
        )
        .holding_broker(broker)
        .estimating_by(estimator.clone()),
    ));
    let core = Arc::new(SessionCore {
        name,
        sign_in_fix: sign_in.fix,
        acp_session_id,
        selection: applier.clone(),
        permissions: permissions.clone(),
        elicitations: elicitations.clone(),
        unrecorded_answers: UnrecordedAnswers::default(),
        takes_images,
        availability,
        projection: projection.clone(),
        incoming: transport.incoming(),
        transport,
        process: process.clone(),
        skills,
        execution_directory: request.execution_directory.clone(),
        resumable,
        can_close: capabilities.session_capabilities.close.0,
        timings,
        stopping,
        turn,
        first_turn_note: StdMutex::new(note.into_first_turn()),
        pricing_refresh: StdMutex::new(estimator.keep_fresh()),
        next_turn: AtomicU64::new(1),
        shutdown_started: AtomicBool::new(false),
        goodbye_started: AtomicBool::new(false),
    });
    let identity = AgentIdentity {
        agent: AgentId::new(provider.id.as_str()),
        selection,
    };
    let connection = ProviderSessionConnection::new(
        identity,
        Some(resume_state),
        Arc::new(AcpSession { core: core.clone() }),
        provider_events(EventSources {
            incoming,
            _process: process,
            projection,
            transport: core.transport.clone(),
            permissions,
            elicitations,
            selection: applier,
        }),
    );
    Ok((core, connection))
}

/// Opens a new session of the Provider's in `cwd`, handed `servers` and told `system_prompt`
/// where there is one, answering what it says of it, its identifier among it.
pub(super) async fn open(
    transport: &AcpTransport,
    sign_in: &SignIn,
    cwd: &str,
    servers: &[McpServer],
    system_prompt: Option<&SystemPrompt>,
    timings: AcpTimings,
) -> Result<SessionSetupResponse, ProviderError> {
    let answer = transport
        .request(
            "session/new",
            &NewSessionParams {
                cwd,
                mcp_servers: servers,
                system_prompt,
            },
            Some(timings.control),
        )
        .await
        .map_err(|failure| setup_failure(sign_in, "open a session", failure))?;
    let name = &sign_in.name;
    serde_json::from_value::<SessionSetupResponse>(answer)
        .ok()
        .filter(|setup| {
            setup
                .session_id
                .as_ref()
                .is_some_and(|session_id| !session_id.is_empty())
        })
        .ok_or_else(|| ProviderError::new(format!("{name} opened a session without naming it")))
}

/// Carries the Provider's session `params` names into this process, handed and told afresh what
/// they say: by `session/resume` where the Provider offers it, falling back to `session/load` only
/// where it answers that it has no `session/resume` after all — never where it answers that it
/// has no such session.
async fn restore(
    transport: &AcpTransport,
    sign_in: &SignIn,
    capabilities: &AgentCapabilities,
    params: &RestoreSessionParams<'_>,
    timings: AcpTimings,
) -> Result<SessionSetupResponse, ProviderError> {
    let name = &sign_in.name;
    if capabilities.session_capabilities.resume.0 {
        match transport
            .restore("session/resume", params, timings.control)
            .await
        {
            Ok(answer) => return Ok(read_setup(answer)),
            Err(failure)
                if failure.code() == Some(METHOD_NOT_FOUND) && capabilities.load_session => {}
            Err(failure) => return Err(restore_failure(sign_in, failure)),
        }
    } else if !capabilities.load_session {
        return Err(lost_conversation(name));
    }
    transport
        .restore("session/load", params, timings.control)
        .await
        .map(read_setup)
        .map_err(|failure| restore_failure(sign_in, failure))
}

fn read_setup(answer: serde_json::Value) -> SessionSetupResponse {
    serde_json::from_value(answer).unwrap_or_default()
}

fn restore_failure(sign_in: &SignIn, failure: RpcFailure) -> ProviderError {
    if matches!(failure.code(), Some(RESOURCE_NOT_FOUND | METHOD_NOT_FOUND)) {
        return lost_conversation(&sign_in.name);
    }
    setup_failure(sign_in, "continue this session", failure)
}

/// The refusal a Session meets whose conversation its Provider can no longer carry on.
fn lost_conversation(name: &str) -> ProviderError {
    ProviderError::new(format!(
        "{name} no longer holds this session, so Shaman cannot continue it; \
         start a new session to carry on"
    ))
}

/// Which Turn is running, if one is: its generation, so a Turn that has settled is never settled
/// again by whatever learns of its end later, and whether it has been asked to stop, which is
/// then how it settles whatever its `session/prompt` answers (ADR 0039).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TurnSlot {
    active: Option<u64>,
    interrupted: bool,
}

/// The answers given the Provider that Shaman has yet to record. The Provider may end its Turn the
/// moment it is answered, and an answer is refused its record once its Turn has ended, so the end
/// waits for these.
#[derive(Default)]
struct UnrecordedAnswers(Arc<watch::Sender<usize>>);

impl UnrecordedAnswers {
    /// Counts an answer unrecorded until what this gives is dropped. Taken before the answer is
    /// written, so a Turn the answer ends always finds it.
    fn hold(&self) -> UnrecordedAnswer {
        self.0.send_modify(|unrecorded| *unrecorded += 1);
        UnrecordedAnswer(self.0.clone())
    }

    async fn recorded(&self) {
        // The sender is held here, so the wait ends only as the count reaches none.
        let _ = self
            .0
            .subscribe()
            .wait_for(|unrecorded| *unrecorded == 0)
            .await;
    }
}

struct UnrecordedAnswer(Arc<watch::Sender<usize>>);

impl Drop for UnrecordedAnswer {
    fn drop(&mut self) {
        self.0.send_modify(|unrecorded| *unrecorded -= 1);
    }
}

/// What one Session's connection holds, shared between the Session, the task following each
/// Turn's `session/prompt`, and the runtime that may say goodbye for it as it stops.
pub(super) struct SessionCore {
    name: Arc<str>,
    /// What fixes the Provider asking for sign-in mid-Turn.
    sign_in_fix: String,
    acp_session_id: String,
    /// What the session runs under, and how a Turn's Selection is applied to it.
    selection: Arc<SelectionApplier>,
    /// The session's permission requests, and the posture they are met with.
    permissions: Arc<PermissionRequests>,
    /// The session's live form-mode elicitation requests, surfaced as Questionnaires.
    elicitations: Arc<ElicitationRequests>,
    unrecorded_answers: UnrecordedAnswers,
    /// Whether the Provider takes a Prompt's images, as its handshake said.
    takes_images: bool,
    /// The runtime's standing verdict that the Provider is usable, which a Provider asking for
    /// sign-in overturns.
    availability: Arc<Availability>,
    /// What the Provider has said so far, which an interrupt asks whether a Continuation of the
    /// Provider's own is running.
    projection: Arc<StdMutex<Projection>>,
    transport: AcpTransport,
    /// Where a Turn's settling goes: in line behind everything the Provider said before it.
    incoming: mpsc::UnboundedSender<AcpIncoming>,
    process: Arc<ProcessGuard>,
    /// Where the Skills a Prompt invokes are read from, in the directory the session works in.
    skills: SkillPlaces,
    execution_directory: std::path::PathBuf,
    resumable: bool,
    can_close: bool,
    timings: AcpTimings,
    stopping: Arc<AtomicBool>,
    turn: watch::Sender<TurnSlot>,
    /// What heads the input of the first Turn this process runs, for the Provider alone: the
    /// Broker's note, or what has changed of it, where the Provider took none as it opened.
    first_turn_note: StdMutex<Option<String>>,
    /// Keeps the rates an unreported Cost is estimated from current until the session stops.
    pricing_refresh: StdMutex<Option<PricingRefresh>>,
    next_turn: AtomicU64,
    shutdown_started: AtomicBool,
    goodbye_started: AtomicBool,
}

impl SessionCore {
    fn first_turn_note(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.first_turn_note
            .lock()
            .expect("ACP first Turn note lock is not poisoned")
    }

    /// Takes the note heading the first Turn this process sends, where it is still owed.
    fn take_first_turn_note(&self) -> Option<String> {
        self.first_turn_note().take()
    }

    /// Owes `note` to the next Turn sent again, since the Turn it was taken for never sent it.
    fn keep_first_turn_note(&self, note: String) {
        self.first_turn_note().get_or_insert(note);
    }

    fn active_turn(&self) -> Option<u64> {
        self.turn.borrow().active
    }

    /// Whether Turn `generation` is running and has been asked to stop.
    fn is_interrupted(&self, generation: u64) -> bool {
        let slot = *self.turn.borrow();
        slot.active == Some(generation) && slot.interrupted
    }

    /// Marks Turn `generation` asked to stop, where it is still running.
    fn mark_interrupted(&self, generation: u64) {
        self.turn.send_if_modified(|slot| {
            if slot.active != Some(generation) {
                return false;
            }
            slot.interrupted = true;
            true
        });
    }

    /// Puts `mark` in line behind everything the Provider has said so far.
    fn mark(&self, mark: SessionMark) {
        let _ = self.incoming.send(AcpIncoming::Session(mark));
    }

    /// Claims the Session's one Turn slot for a new Turn.
    fn claim_turn(&self) -> Option<u64> {
        let generation = self.next_turn.fetch_add(1, Ordering::Relaxed);
        self.turn
            .send_if_modified(|slot| {
                if slot.active.is_some() {
                    return false;
                }
                *slot = TurnSlot {
                    active: Some(generation),
                    interrupted: false,
                };
                true
            })
            .then_some(generation)
    }

    /// Settles Turn `generation` as `ending` says, answering whether this was what settled it. A
    /// cancel it was asked no longer stands, and a permission it asked and never had answered is
    /// no longer waited on.
    fn settle_with(&self, generation: u64, ending: TurnEnding) -> bool {
        let settled = self.turn.send_if_modified(|slot| {
            if slot.active != Some(generation) {
                return false;
            }
            *slot = TurnSlot::default();
            true
        });
        if settled {
            self.transport.end_turn();
            self.permissions.forget_all();
            self.mark(SessionMark::TurnEnded(ending));
        }
        settled
    }

    /// Waits at most `bound` for Turn `generation` to settle, answering whether it did.
    async fn settled_within(&self, generation: u64, bound: Duration) -> bool {
        timeout(bound, self.settled(generation)).await.is_ok()
    }

    /// Waits for Turn `generation` to settle.
    async fn settled(&self, generation: u64) {
        let mut slot = self.turn.subscribe();
        let _ = slot.wait_for(|slot| slot.active != Some(generation)).await;
    }

    /// Asks the running Turn, if there is one, to stop, and waits at most `bound` for it to.
    /// Every permission the Provider is still waiting on is answered `cancelled` as the request
    /// goes, and every one it asks from here until the Turn settles as it arrives, as ACP v1
    /// requires. Answers the Turn asked to stop and whether it did.
    async fn cancel_turn(&self, bound: Duration) -> Option<(u64, bool)> {
        let generation = self.active_turn()?;
        self.mark_interrupted(generation);
        self.mark(SessionMark::TurnInterrupting);
        self.transport.begin_cancel();
        // Taken before the Provider hears of the cancel: it may end the Turn at once, and a Turn
        // that ends forgets the requests it left waiting, which must be answered all the same.
        let waiting = self.transport.take_waiting();
        // A Provider that is gone already has its end reported by the connection.
        let _ = self
            .transport
            .notify(
                "session/cancel",
                &SessionIdParams {
                    session_id: &self.acp_session_id,
                },
            )
            .await;
        self.transport.answer_cancelled(waiting).await;
        self.permissions.forget_all();
        self.elicitations.forget_all();
        Some((generation, self.settled_within(generation, bound).await))
    }

    /// Says goodbye to the Provider before its process stops, once however often it is asked:
    /// asks a running Turn to stop, as an interrupt does, and closes the Provider's session where
    /// it offers that, taking an answer that it has no such session for one already closed.
    /// Hurried when the runtime is stopping with the Server. Whoever waits on it may stop waiting
    /// sooner; the process stops all the same ([`AcpSession::shutdown`]).
    pub(super) async fn say_goodbye(&self) {
        if self.goodbye_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let stopping = self.stopping.load(Ordering::Acquire);
        let cancel_bound = if stopping {
            self.timings.shutdown_cancel
        } else {
            self.timings.interrupt
        };
        self.cancel_turn(cancel_bound).await;
        if !self.can_close {
            return;
        }
        let bound = if stopping {
            self.timings.shutdown_close
        } else {
            self.timings.close
        };
        match self
            .transport
            .request(
                "session/close",
                &SessionIdParams {
                    session_id: &self.acp_session_id,
                },
                Some(bound),
            )
            .await
        {
            Ok(_) => {}
            Err(failure) if failure.code() == Some(RESOURCE_NOT_FOUND) => {}
            Err(failure) => tracing::debug!(
                provider = %self.name,
                "ACP Provider did not close its session: {failure}"
            ),
        }
    }
}

impl SessionCore {
    /// The text `prompt` is sent as, with `head` ahead of it and each Skill it invokes read again
    /// from the disk ahead of its words ([`SkillPlaces::lower`]), off the async runtime since it
    /// may read files.
    async fn lower_prompt(
        &self,
        prompt: ProviderPrompt,
        head: Option<String>,
    ) -> Result<String, ProviderError> {
        let skills = self.skills.clone();
        let name = self.name.clone();
        let execution_directory = self.execution_directory.clone();
        tokio::task::spawn_blocking(move || skills.lower(&name, &execution_directory, prompt, head))
            .await
            .map_err(|error| {
                ProviderError::new(format!(
                    "{} was not sent this prompt: its skills could not be read: {error}",
                    self.name
                ))
            })?
    }

    /// Sends `session/cancel` and answers every permission still waiting `cancelled`. A Turn
    /// whose `session/prompt` will not settle within the interrupt bound settles interrupted, and
    /// the Provider's process is ended under it (ADR 0039).
    async fn interrupt(&self) -> Result<ProviderInterruption, ProviderError> {
        let Some((generation, settled)) = self.cancel_turn(self.timings.interrupt).await else {
            // A Continuation the Provider began compacting runs no `session/prompt` to cancel:
            // it settles interrupted, and the compaction goes on unrecorded. The mark goes in
            // line whatever the projection has read so far, so one whose start the Provider
            // sent before this interrupt is interrupted as it is published, even where the
            // projection has yet to read that start.
            self.mark(SessionMark::ContinuationInterrupted);
            let continuing = self
                .projection
                .lock()
                .expect("ACP projection lock is not poisoned")
                .is_continuing();
            return Ok(if continuing {
                ProviderInterruption::Stopped
            } else {
                ProviderInterruption::AlreadyEnded
            });
        };
        // A Turn that settled after all, between the wait ending and this, has nothing left
        // to end its process for.
        if !settled && self.settle_with(generation, TurnEnding::new(TurnOutcome::Interrupted)) {
            tracing::warn!(
                provider = %self.name,
                "ACP Provider did not stop its turn when asked; its process was ended"
            );
            self.process.terminate();
        }
        Ok(ProviderInterruption::Stopped)
    }
}

/// Runs Turn `generation`: applies its `selection` to the session, then sends its `prompt` and
/// follows it to its answer. A Turn asked to stop while its Selection is applied stops waiting on
/// the Provider at once and settles interrupted, never reaching it, so an interrupt finds it
/// settled and has no process to end.
async fn run_turn(
    core: Arc<SessionCore>,
    generation: u64,
    selection: AgentSelection,
    prompt: Vec<OutgoingContent>,
) {
    let applied = {
        let mut slot = core.turn.subscribe();
        tokio::select! {
            biased;
            _ = slot.wait_for(|slot| slot.active != Some(generation) || slot.interrupted) => false,
            () = core.selection.apply(&core.transport, &selection, core.timings.control) => true,
        }
    };
    if !applied || core.active_turn() != Some(generation) || core.is_interrupted(generation) {
        core.settle_with(generation, TurnEnding::new(TurnOutcome::Interrupted));
        return;
    }
    let effective = core.selection.effective(&selection);
    core.mark(SessionMark::Reselected(effective.selection));
    if !effective.unconfirmed.is_empty() {
        core.mark(SessionMark::Status(format!(
            "{} did not say it runs {} as this turn asked",
            core.name,
            effective.unconfirmed.join(" and ")
        )));
    }
    // The note heading the first Turn is spent only on a prompt sent: a Turn that settles before
    // it reaches the Provider leaves it to the next.
    let note = core.take_first_turn_note();
    let mut prompt = prompt;
    if let Some(note) = &note {
        prompt.insert(0, OutgoingContent::Text { text: note.clone() });
    }
    let reply = core
        .transport
        .send_request(
            "session/prompt",
            &PromptParams {
                session_id: &core.acp_session_id,
                prompt,
            },
            RequestKind::Turn,
        )
        .await;
    if reply.is_err()
        && let Some(note) = note
    {
        core.keep_first_turn_note(note);
    }
    match reply {
        // Followed holding the Session only weakly, so one let go of mid-Turn is not kept
        // running for an answer that may never come.
        Ok(reply) => {
            let weak = Arc::downgrade(&core);
            drop(core);
            follow_prompt(weak, generation, reply).await;
        }
        // A connection that cannot be written to reports its own end.
        Err(failure) => {
            tracing::debug!(provider = %core.name, "ACP Provider was not sent the prompt: {failure}");
            core.settle_with(generation, TurnEnding::new(TurnOutcome::Unreported));
        }
    }
}

/// Follows Turn `generation`'s `session/prompt` to its answer and settles the Turn as it says,
/// unless something else settled it first; a Turn asked to stop settles interrupted, whatever
/// the answer. It holds the Session only weakly, so a Session let go of mid-Turn is not kept
/// running, process and all, for an answer that may never come.
async fn follow_prompt(core: Weak<SessionCore>, generation: u64, reply: PendingReply) {
    // Held until the Turn's end is in line, so nothing the Provider says after its answer lands
    // in the Turn.
    let (answer, _in_line) = reply.wait_in_line().await;
    let Some(core) = core.upgrade() else {
        return;
    };
    // An interrupt that runs out of patience settles the Turn itself, whatever is unrecorded.
    tokio::select! {
        () = core.unrecorded_answers.recorded() => {}
        () = core.settled(generation) => {}
    }
    let interrupted = core.is_interrupted(generation);
    let ending = match answer {
        // A connection that ended reports its own end, and a Session stopping reports nothing.
        Err(failure) if failure.code().is_none() => TurnEnding::new(TurnOutcome::Unreported),
        Ok(answer) => {
            let response: PromptResponse = serde_json::from_value(answer).unwrap_or_default();
            TurnEnding {
                outcome: if interrupted {
                    TurnOutcome::Interrupted
                } else {
                    TurnOutcome::Stopped(response.stop_reason)
                },
                usage: response.usage,
            }
        }
        Err(_) if interrupted => TurnEnding::new(TurnOutcome::Interrupted),
        // A Provider that lets a session open signed out may ask for sign-in only now, so the
        // verdict that it was usable no longer stands.
        Err(failure) if failure.code() == Some(AUTH_REQUIRED) => {
            core.availability.forget();
            TurnEnding::new(TurnOutcome::Failed(format!(
                "{} is not signed in: {}",
                core.name, core.sign_in_fix
            )))
        }
        Err(failure) => TurnEnding::new(TurnOutcome::Failed(failure.to_string())),
    };
    core.settle_with(generation, ending);
}

/// A Prompt's Attachment as the image block ACP takes, its bytes in base64.
fn image_block(attachment: &ProviderAttachment) -> OutgoingContent {
    OutgoingContent::Image {
        data: STANDARD.encode(&attachment.bytes),
        mime_type: attachment.mime_type.clone(),
    }
}

struct AcpSession {
    core: Arc<SessionCore>,
}

impl ProviderSession for AcpSession {
    /// Meets every permission request from now on under `posture`, at once and mid-Turn alike,
    /// leaving every Approval already raised to the user (ADR 0026).
    fn update_approval_posture(
        &self,
        posture: ApprovalPosture,
        _has_active_work: bool,
    ) -> ProviderFuture<'_, ProviderPostureApplication> {
        Box::pin(async move {
            self.core.permissions.adopt(&posture)?;
            Ok(ProviderPostureApplication::Applied)
        })
    }

    /// Answers the request Approval `id` was raised for with the Provider's first option that
    /// allows, or declines, once. Accepting it for the session allows what it asked for the rest
    /// of the Session's life on this Server; declining and interrupting stops the Turn after.
    fn submit_decision(
        &self,
        id: ApprovalId,
        decision: Decision,
    ) -> ProviderFuture<'_, ProviderDecisionDelivery> {
        Box::pin(async move {
            let core = &self.core;
            let Some(held) = core.permissions.take(id) else {
                return Err(ProviderError::decision_withdrawn(format!(
                    "{} no longer waits on this approval",
                    core.name
                )));
            };
            let reply = match decision {
                Decision::Accept | Decision::AcceptForSession => Reply::Allow,
                // Refused before it reaches a Provider; declined were it ever to.
                Decision::Decline | Decision::DeclineAndInterrupt | Decision::Unknown => {
                    Reply::Reject
                }
            };
            let outcome = reply.outcome(&held.options);
            // An allowance stands only where the Provider was told to allow: one offered no
            // option to allow once with is answered `cancelled`, and allows nothing more.
            let allowed = reply == Reply::Allow && outcome != PermissionOutcome::Cancelled;
            let unrecorded = core.unrecorded_answers.hold();
            let answered = core
                .transport
                .answer_permission(&held.request_id, outcome)
                .await?;
            if !answered {
                return Err(ProviderError::decision_withdrawn(format!(
                    "{} no longer waits on this approval",
                    core.name
                )));
            }
            if decision == Decision::AcceptForSession
                && allowed
                && let Some(scope) = held.scope
            {
                core.permissions.allow_for_session(scope);
            }
            let core = core.clone();
            Ok(ProviderDecisionDelivery::with_follow_up(Box::pin(
                async move {
                    // Let go of first: the interrupt waits for the Turn to end.
                    drop(unrecorded);
                    if decision == Decision::DeclineAndInterrupt {
                        core.interrupt().await?;
                    }
                    Ok(())
                },
            )))
        })
    }

    /// Answers the `elicitation/create` Questionnaire `id` was raised for with `accept` and the
    /// encoded schema fields, or `decline` when declined. Validation errors leave the request live
    /// so the user can fix their draft and retry.
    fn submit_questionnaire(
        &self,
        id: QuestionnaireId,
        submission: QuestionnaireSubmission,
    ) -> ProviderFuture<'_, ProviderQuestionnaireDelivery> {
        Box::pin(async move {
            let core = &self.core;
            let (request_id, response) =
                core.elicitations.take_answer(id, submission, &core.name)?;
            let unrecorded = core.unrecorded_answers.hold();
            let answered = core
                .transport
                .answer_elicitation(&request_id, response)
                .await?;
            if !answered {
                return Err(ProviderError::new(format!(
                    "{} no longer waits on this questionnaire",
                    core.name
                )));
            }
            Ok(ProviderQuestionnaireDelivery::holding(unrecorded))
        })
    }

    fn start_turn(&self, input: ProviderTurnInput) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            let core = &self.core;
            if core.shutdown_started.load(Ordering::Acquire) {
                return Err(ProviderError::new(format!(
                    "this {} session is shutting down",
                    core.name
                )));
            }
            // An image is never dropped from a Prompt to a Provider that takes none: the Prompt
            // is refused whole.
            if !core.takes_images
                && input
                    .input
                    .prompt
                    .as_ref()
                    .is_some_and(|prompt| !prompt.attachments.is_empty())
            {
                return Err(ProviderError::new(format!(
                    "{} cannot take a prompt's attachments, so Shaman did not send it",
                    core.name
                )));
            }
            let prompt = input
                .input
                .lower(
                    &core.name,
                    |reports| vec![OutgoingContent::Text { text: reports }],
                    async |mut prompt, head| {
                        let attachments = std::mem::take(&mut prompt.attachments);
                        let mut blocks = vec![OutgoingContent::Text {
                            text: core.lower_prompt(prompt, head).await?,
                        }];
                        blocks.extend(attachments.iter().map(image_block));
                        Ok(blocks)
                    },
                )
                .await?;
            if let Some(posture) = &input.approval_posture {
                core.permissions.adopt(posture)?;
            }
            let Some(generation) = core.claim_turn() else {
                return Err(ProviderError::new(format!(
                    "{} is already working on a turn",
                    core.name
                )));
            };

            // Ahead of the prompt, so every update it brings falls in the Turn.
            core.mark(SessionMark::TurnBegan(input.selection.clone()));
            // The Turn runs on its own from here, its Selection applied and then its prompt
            // sent, so an interrupt reaches it however long the Provider takes over either.
            tokio::spawn(run_turn(core.clone(), generation, input.selection, prompt));
            Ok(())
        })
    }

    fn steer_turn(&self, _input: ProviderSteerInput) -> ProviderFuture<'_, ()> {
        Box::pin(async {
            Err(ProviderError::new(
                "This provider does not support steering an active turn",
            ))
        })
    }

    fn can_stop_when_idle(&self) -> bool {
        self.core.resumable
    }

    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption> {
        Box::pin(self.core.interrupt())
    }

    // An ACP Provider reports no Subagent of its own to Shaman, so none is left to stop.
    fn stop_subagents(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    // Nor any Watch.
    fn stop_watches(
        &self,
        _watches: Vec<crate::provider::ProviderWatchId>,
    ) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    /// Says goodbye to the Provider, then closes its stdin and lets its process exit, ending it
    /// after the exit grace if it will not. Whoever waits on the stop may abandon it — the Server
    /// bounds every Session's stop more tightly than a goodbye to a Provider that answers nothing
    /// may take — and the process is stopped as the stop is let go of, however far it got.
    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            let core = &self.core;
            if core.shutdown_started.swap(true, Ordering::AcqRel) {
                return core.process.wait_until_stopped().await;
            }
            let _stopped = StopOnDrop(&core.process);
            core.pricing_refresh
                .lock()
                .expect("ACP pricing refresh lock is not poisoned")
                .take();
            core.say_goodbye().await;
            core.process.begin_shutdown();
            core.transport.close().await;
            core.process.wait_until_stopped().await
        })
    }
}

/// Begins stopping a process as it is dropped, however the stop that holds it ends.
struct StopOnDrop<'a>(&'a ProcessGuard);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.begin_shutdown();
    }
}

/// What a Session's event stream reads from and answers through.
struct EventSources {
    incoming: mpsc::UnboundedReceiver<AcpIncoming>,
    /// Held for as long as the stream is.
    _process: Arc<ProcessGuard>,
    projection: Arc<StdMutex<Projection>>,
    transport: AcpTransport,
    permissions: Arc<PermissionRequests>,
    elicitations: Arc<ElicitationRequests>,
    selection: Arc<SelectionApplier>,
}

/// The Session's events, in the order the Provider said what they come from, each projected as
/// it is read. A permission request is decided as it is read, behind every update of its tool
/// call the Provider sent before it. Holding the stream holds the Provider's process.
fn provider_events(sources: EventSources) -> ProviderEventStream {
    struct Pump {
        sources: EventSources,
        /// What the projection made of the last thing read, not yet handed on.
        projected: VecDeque<ProviderEvent>,
    }
    Box::pin(stream::unfold(
        Some(Pump {
            sources,
            projected: VecDeque::new(),
        }),
        |pump| async move {
            let mut pump = pump?;
            loop {
                if let Some(event) = pump.projected.pop_front() {
                    return Some((Ok(event.into()), Some(pump)));
                }
                let sources = &mut pump.sources;
                let projected = match sources.incoming.recv().await? {
                    AcpIncoming::Lost(error) => return Some((Err(error), None)),
                    AcpIncoming::Closed => return None,
                    AcpIncoming::Update(notification) => {
                        let reselects = notification.update.changes_selection();
                        let mut projection = sources
                            .projection
                            .lock()
                            .expect("ACP projection lock is not poisoned");
                        let mut events =
                            projection.update(&notification.session_id, notification.update);
                        // What the session runs under changed: a Turn running is told.
                        if reselects {
                            let effective = sources.selection.effective(projection.selection());
                            events.extend(projection.reselect(effective.selection));
                        }
                        events
                    }
                    AcpIncoming::Session(mark) => {
                        if matches!(mark, SessionMark::TurnEnded(_)) {
                            sources.transport.forget_elicitations();
                            sources.elicitations.forget_all();
                        }
                        sources
                            .projection
                            .lock()
                            .expect("ACP projection lock is not poisoned")
                            .mark(mark)
                    }
                    AcpIncoming::PermissionRequested { request_id, params } => {
                        let (call, mut events) = sources
                            .projection
                            .lock()
                            .expect("ACP projection lock is not poisoned")
                            .permission_requested(&params.tool_call);
                        match sources
                            .permissions
                            .handle(request_id.clone(), &call, params.options)
                        {
                            Handling::Answer(outcome) => {
                                // A connection gone reports its own end.
                                let _ = sources
                                    .transport
                                    .answer_permission(&request_id, outcome)
                                    .await;
                            }
                            Handling::Raise {
                                approval,
                                tool_activity_id,
                            } => events.push(ProviderEvent::ApprovalRequested {
                                approval,
                                tool_activity_id: Some(tool_activity_id),
                            }),
                        }
                        events
                    }
                    AcpIncoming::ElicitationRequested { request_id, params } => {
                        if !sources.transport.is_elicitation_pending(&request_id) {
                            Vec::new()
                        } else {
                            match sources.elicitations.handle(request_id.clone(), params) {
                                ElicitationHandling::Reject { code, message } => {
                                    let _ = sources
                                        .transport
                                        .reject_elicitation(&request_id, code, message)
                                        .await;
                                    Vec::new()
                                }
                                ElicitationHandling::Answer(response) => {
                                    let _ = sources
                                        .transport
                                        .answer_elicitation(&request_id, response)
                                        .await;
                                    Vec::new()
                                }
                                ElicitationHandling::Raise(questionnaire) => {
                                    vec![ProviderEvent::QuestionnaireRequested { questionnaire }]
                                }
                            }
                        }
                    }
                    AcpIncoming::ElicitationCancelled { request_id } => sources
                        .elicitations
                        .cancel_by_request_id(&request_id)
                        .map(|id| vec![ProviderEvent::QuestionnaireWithdrawn { id }])
                        .unwrap_or_default(),
                };
                pump.projected.extend(projected);
            }
        },
    ))
}
