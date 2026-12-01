//! One ACP Provider process for one Shaman Session, from its handshake to its goodbye.
//!
//! [`start`] launches the process in the Session's Execution Directory, agrees protocol 1 with
//! it, and opens the Provider's own session: a new one, or the one the Session's Resume State
//! names, resumed by `session/resume` where the Provider offers it and loaded by `session/load`
//! where it offers that instead. Replay of a restored conversation is suppressed by the
//! transport, so the Transcript Shaman already holds is never told twice. A Turn is one
//! `session/prompt`, which an interrupt asks to stop with `session/cancel` and ends the process
//! under if it will not. A Session whose Provider can carry it into a fresh process may be
//! stopped while idle; one whose Provider cannot keeps its process. What the Provider says of the
//! session reaches the Transcript through its [`Projection`], in the order it said it.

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
    sync::{mpsc, watch},
    time::{Duration, timeout},
};

use super::{
    AcpProvider, AcpTimings, Availability, default_selection,
    projection::{CarriedCost, Projection, SessionMark, TurnEnding, TurnOutcome},
    setup_failure, sign_in_fix,
    transport::{AcpIncoming, AcpLaunch, AcpTransport, PendingReply, RequestKind, RpcFailure},
    wire::{
        AUTH_REQUIRED, AgentCapabilities, InitializeParams, InitializeResponse, METHOD_NOT_FOUND,
        NewSessionParams, OutgoingContent, PROTOCOL_VERSION, PromptParams, PromptResponse,
        RESOURCE_NOT_FOUND, RestoreSessionParams, SessionIdParams, SessionSetupResponse,
    },
};
use crate::{
    protocol::{AgentId, AgentIdentity, ProviderUnavailability},
    provider::{
        ProviderAttachment, ProviderError, ProviderEvent, ProviderEventStream, ProviderFuture,
        ProviderInterruption, ProviderPostureApplication, ProviderResumeState, ProviderSession,
        ProviderSessionConnection, ProviderSessionRequest, ProviderSteerInput, ProviderTurnInput,
        harness::{ProcessGuard, ProcessRegistry},
        headed_text,
    },
};

/// What Shaman keeps to carry a Session's conversation into the Provider's next process: the
/// Provider's own session, the directory it was opened in, whether the Provider could carry it
/// at all, which decides what that next process is asked, and the running total of its cost.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct AcpResumeState {
    pub(super) acp_session_id: String,
    /// Kept, not yet read: ACP fixes a session's `cwd` when it opens, and the Move gate an ACP
    /// Provider's `supports_move` will close is what compares it.
    pub(super) cwd: String,
    pub(super) resumable: bool,
    /// The cost the Provider has reported over its session, where it has reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cost: Option<CarriedCost>,
}

/// Launches the Provider and agrees protocol 1 with it, without opening a session, to learn that
/// it can be started at all, answering what it advertised.
pub(super) async fn probe(
    provider: &AcpProvider,
    processes: ProcessRegistry,
    timings: AcpTimings,
) -> Result<AgentCapabilities, ProviderError> {
    let AcpLaunch {
        transport,
        incoming: _incoming,
        process,
    } = AcpTransport::launch(&provider.harness(None), processes).await?;
    let agreed = handshake(&transport, &provider.display_name, timings).await;
    process.begin_shutdown();
    transport.close().await;
    agreed
}

/// Agrees protocol 1 with a launched Provider, answering what it advertised.
async fn handshake(
    transport: &AcpTransport,
    name: &str,
    timings: AcpTimings,
) -> Result<AgentCapabilities, ProviderError> {
    let answer = transport
        .request(
            "initialize",
            &InitializeParams::shaman(),
            Some(timings.initialize),
        )
        .await
        .map_err(|failure| setup_failure(name, "start", failure))?;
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
        return Ok(response.agent_capabilities);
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

    let AcpLaunch {
        transport,
        incoming,
        process,
    } = AcpTransport::launch(
        &provider.harness(Some(request.execution_directory.clone())),
        processes,
    )
    .await?;
    let capabilities = handshake(&transport, &name, timings).await?;
    let takes_images = capabilities.prompt_capabilities.image;
    // What the runtime declares follows the latest handshake. A Client reads it with the
    // catalog, which no runtime can ask to be published again, so one whose handshake differs
    // from the probe's is told at the next catalog read; until then this Session still refuses
    // a Prompt carrying an image it does not take, and sends one it does.
    image_attachments.store(takes_images, Ordering::Release);
    let (acp_session_id, cost) = match stored {
        Some(stored) => {
            restore(
                &transport,
                &name,
                &capabilities,
                &stored.acp_session_id,
                &cwd,
                timings,
            )
            .await?;
            (stored.acp_session_id, stored.cost)
        }
        None => (open(&transport, &name, &cwd, timings).await?, None),
    };
    let resumable = capabilities.can_resume();
    let resume = AcpResumeState {
        acp_session_id: acp_session_id.clone(),
        cwd,
        resumable,
        cost,
    };
    let resume_state = ProviderResumeState::new(
        serde_json::to_value(&resume).expect("ACP Resume State serializes"),
    );

    let (turn, _) = watch::channel(TurnSlot::default());
    let projection = Arc::new(StdMutex::new(Projection::new(
        name.clone(),
        provider.id.as_str(),
        resume,
        default_selection(&provider.id),
    )));
    let core = Arc::new(SessionCore {
        name,
        acp_session_id,
        takes_images,
        availability,
        projection: projection.clone(),
        incoming: transport.incoming(),
        transport,
        process: process.clone(),
        resumable,
        can_close: capabilities.session_capabilities.close.0,
        timings,
        stopping,
        turn,
        next_turn: AtomicU64::new(1),
        shutdown_started: AtomicBool::new(false),
        goodbye_started: AtomicBool::new(false),
    });
    let identity = AgentIdentity {
        agent: AgentId::new(provider.id.as_str()),
        selection: default_selection(&provider.id),
    };
    let connection = ProviderSessionConnection::new(
        identity,
        Some(resume_state),
        Arc::new(AcpSession { core: core.clone() }),
        provider_events(incoming, process, projection),
    );
    Ok((core, connection))
}

/// Opens a new session of the Provider's in `cwd`, answering its identifier.
async fn open(
    transport: &AcpTransport,
    name: &str,
    cwd: &str,
    timings: AcpTimings,
) -> Result<String, ProviderError> {
    let answer = transport
        .request(
            "session/new",
            &NewSessionParams {
                cwd,
                mcp_servers: Vec::new(),
            },
            Some(timings.control),
        )
        .await
        .map_err(|failure| setup_failure(name, "open a session", failure))?;
    serde_json::from_value::<SessionSetupResponse>(answer)
        .ok()
        .and_then(|setup| setup.session_id)
        .filter(|session_id| !session_id.is_empty())
        .ok_or_else(|| ProviderError::new(format!("{name} opened a session without naming it")))
}

/// Carries the Provider's session `session_id` into this process: by `session/resume` where the
/// Provider offers it, falling back to `session/load` only where it answers that it has no
/// `session/resume` after all — never where it answers that it has no such session.
async fn restore(
    transport: &AcpTransport,
    name: &str,
    capabilities: &AgentCapabilities,
    session_id: &str,
    cwd: &str,
    timings: AcpTimings,
) -> Result<SessionSetupResponse, ProviderError> {
    let params = RestoreSessionParams {
        session_id,
        cwd,
        mcp_servers: Vec::new(),
    };
    if capabilities.session_capabilities.resume.0 {
        match transport
            .restore("session/resume", &params, timings.control)
            .await
        {
            Ok(answer) => return Ok(read_setup(answer)),
            Err(failure)
                if failure.code() == Some(METHOD_NOT_FOUND) && capabilities.load_session => {}
            Err(failure) => return Err(restore_failure(name, failure)),
        }
    } else if !capabilities.load_session {
        return Err(lost_conversation(name));
    }
    transport
        .restore("session/load", &params, timings.control)
        .await
        .map(read_setup)
        .map_err(|failure| restore_failure(name, failure))
}

fn read_setup(answer: serde_json::Value) -> SessionSetupResponse {
    serde_json::from_value(answer).unwrap_or_default()
}

fn restore_failure(name: &str, failure: RpcFailure) -> ProviderError {
    if matches!(failure.code(), Some(RESOURCE_NOT_FOUND | METHOD_NOT_FOUND)) {
        return lost_conversation(name);
    }
    setup_failure(name, "continue this session", failure)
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

/// What one Session's connection holds, shared between the Session, the task following each
/// Turn's `session/prompt`, and the runtime that may say goodbye for it as it stops.
pub(super) struct SessionCore {
    name: Arc<str>,
    acp_session_id: String,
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
    resumable: bool,
    can_close: bool,
    timings: AcpTimings,
    stopping: Arc<AtomicBool>,
    turn: watch::Sender<TurnSlot>,
    next_turn: AtomicU64,
    shutdown_started: AtomicBool,
    goodbye_started: AtomicBool,
}

impl SessionCore {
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
            self.mark(SessionMark::TurnEnded(ending));
        }
        settled
    }

    /// Waits at most `bound` for Turn `generation` to settle, answering whether it did.
    async fn settled_within(&self, generation: u64, bound: Duration) -> bool {
        let mut slot = self.turn.subscribe();
        timeout(bound, slot.wait_for(|slot| slot.active != Some(generation)))
            .await
            .is_ok()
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
        self.transport.cancel_permissions().await;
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
            let name = &core.name;
            TurnEnding::new(TurnOutcome::Failed(format!(
                "{name} is not signed in: {}",
                sign_in_fix(name)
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
    fn update_approval_posture(
        &self,
        _posture: crate::protocol::ApprovalPosture,
        _has_active_work: bool,
    ) -> ProviderFuture<'_, ProviderPostureApplication> {
        let name = self.core.name.clone();
        Box::pin(async move {
            Err(ProviderError::new(format!(
                "{name} takes no approval posture yet"
            )))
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
                            text: headed_text(head, prompt.text),
                        }];
                        blocks.extend(attachments.iter().map(image_block));
                        Ok(blocks)
                    },
                )
                .await?;
            let Some(generation) = core.claim_turn() else {
                return Err(ProviderError::new(format!(
                    "{} is already working on a turn",
                    core.name
                )));
            };
            // Ahead of the prompt, so every update it brings falls in the Turn.
            core.mark(SessionMark::TurnBegan(input.selection));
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
            match reply {
                Ok(reply) => {
                    tokio::spawn(follow_prompt(Arc::downgrade(core), generation, reply));
                    Ok(())
                }
                Err(failure) => {
                    core.settle_with(generation, TurnEnding::new(TurnOutcome::Unreported));
                    Err(failure.into_error())
                }
            }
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

    /// Sends `session/cancel` and answers every permission still waiting `cancelled`. A Turn
    /// whose `session/prompt` will not settle within the interrupt bound settles interrupted, and
    /// the Provider's process is ended under it (ADR 0039).
    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption> {
        Box::pin(async move {
            let core = &self.core;
            let Some((generation, settled)) = core.cancel_turn(core.timings.interrupt).await else {
                // A Continuation the Provider began compacting runs no `session/prompt` to cancel:
                // it settles interrupted, and the compaction goes on unrecorded. The mark goes in
                // line whatever the projection has read so far, so one whose start the Provider
                // sent before this interrupt is interrupted as it is published, even where the
                // projection has yet to read that start.
                core.mark(SessionMark::ContinuationInterrupted);
                let continuing = core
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
            if !settled && core.settle_with(generation, TurnEnding::new(TurnOutcome::Interrupted)) {
                tracing::warn!(
                    provider = %core.name,
                    "ACP Provider did not stop its turn when asked; its process was ended"
                );
                core.process.terminate();
            }
            Ok(ProviderInterruption::Stopped)
        })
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

/// The Session's events, in the order the Provider said what they come from, each projected as
/// it is read. Holding the stream holds the Provider's process.
fn provider_events(
    incoming: mpsc::UnboundedReceiver<AcpIncoming>,
    process: Arc<ProcessGuard>,
    projection: Arc<StdMutex<Projection>>,
) -> ProviderEventStream {
    struct Pump {
        incoming: mpsc::UnboundedReceiver<AcpIncoming>,
        projection: Arc<StdMutex<Projection>>,
        /// What the projection made of the last thing read, not yet handed on.
        projected: VecDeque<ProviderEvent>,
        _process: Arc<ProcessGuard>,
    }
    Box::pin(stream::unfold(
        Some(Pump {
            incoming,
            projection,
            projected: VecDeque::new(),
            _process: process,
        }),
        |pump| async move {
            let mut pump = pump?;
            loop {
                if let Some(event) = pump.projected.pop_front() {
                    return Some((Ok(event.into()), Some(pump)));
                }
                let projected = match pump.incoming.recv().await? {
                    AcpIncoming::Lost(error) => return Some((Err(error), None)),
                    AcpIncoming::Closed => return None,
                    AcpIncoming::Update(notification) => pump
                        .projection
                        .lock()
                        .expect("ACP projection lock is not poisoned")
                        .update(&notification.session_id, notification.update),
                    AcpIncoming::Session(mark) => pump
                        .projection
                        .lock()
                        .expect("ACP projection lock is not poisoned")
                        .mark(mark),
                    // What the Provider asks permission for reaches Approvals; until they read
                    // it, it is held until an interrupt answers it or its Turn settles.
                    AcpIncoming::PermissionRequested { .. } => {
                        tracing::debug!(
                            "holding a permission request until an interrupt answers it or its turn settles"
                        );
                        Vec::new()
                    }
                };
                pump.projected.extend(projected);
            }
        },
    ))
}
