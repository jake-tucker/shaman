//! One Copilot Session on the shared harness process, and the Turns it runs.
//!
//! Copilot keeps the Agent Selection on the Session rather than taking it per request: the Model,
//! its reasoning effort, its context tier, and on `auto` its Routing Tier are Session state the CLI
//! holds between Turns. A
//! Turn whose Selection differs from the one in force therefore switches the Session onto it
//! before delivering the Prompt, which is also how a Session created before Shaman knew the
//! Selection — [`ProviderSessionRequest`] carries none — arrives at the right Model. A fresh
//! Session may report no Model at all, because Shaman creates it without one and the CLI resolves
//! nothing until asked: that is a Session with no Selection in force, not a failure, and the first
//! Turn puts one in force by switching.
//!
//! Copilot addresses its own Session by the identifier the client gave it at creation and keeps
//! the work behind it on disk, so that identifier is the whole of Shaman's Resume State here: a Shaman
//! Session that was restored asks Copilot to resume its Copilot Session rather than to create one,
//! and it picks up where it stopped.

use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, Mutex as StdMutex},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use copilot_sdk::{
    Attachment, CreateSessionOptions, DeliveryMode, MessageOptions, ProgrammaticToolCallingConfig,
    ResumeSessionOptions, SessionId as CopilotSessionId, SessionToolOptions, SetModelOptions,
    ToolSearchConfig,
    rpc::{CurrentModel, HistoryCompactRequest, HistoryCompactRequestTrigger, TasksCancelRequest},
    session::Session as NativeSession,
    session_events::{AutoTier, ContextTier},
    types::AutoTierPreference,
};
use serde::{Deserialize, Serialize};
use tokio::time::{Duration, timeout};

use super::{
    CONTEXT_TIER_OPTION_ID, COPILOT_AGENT_ID, COPILOT_CLIENT_NAME, COPILOT_FAILURE_FALLBACK,
    COPILOT_HARNESS_NAME, COPILOT_PROVIDER_ID, REASONING_EFFORT_OPTION_ID,
    broker::{broker_mcp_servers, broker_system_message},
    catalog::{AUTO_MODEL_ID, model_descriptors, tier_id},
    copilot_error, copilot_error_context,
    projection::{
        ApprovalFeed, CopilotCorrelation, ManualCompactionAnswer, SteerAdmission, TaskRosterSource,
        TimelineAnswers, provider_events,
    },
    skills::CopilotSkills,
    transport::CopilotConnection,
};
use crate::{
    protocol::{
        AgentId, AgentIdentity, AgentSelection, CopilotSettings, Decision, ModelDescriptor,
        ModelId, ModelOptionChoiceId, ModelOptionId, ModelOptionSelection, ModelOptionValue,
        ProviderId, ROUTING_TIER_OPTION_ID,
    },
    provider::{
        AttributedProviderEvent, ProviderAttachment, ProviderCompactionInput, ProviderError,
        ProviderFuture, ProviderInterruption, ProviderResumeState, ProviderSession,
        ProviderSessionConnection, ProviderSessionRequest, ProviderSteerInput, ProviderTurnInput,
        ProviderWatchId, concise_remote_message, harness::SharedHarnessHandle, headed_text,
    },
};

/// How long an interrupt waits for the CLI to acknowledge the whole-loop abort. Long enough for a
/// busy loop to answer, short enough that a user who asked for the work to stop is not left
/// watching a Turn that is never going to settle.
pub(super) const INTERRUPT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Everything Shaman must remember about a Copilot Session to continue it after a restart: the
/// identifier Copilot files it under. Shaman never reads what Copilot keeps behind that identifier,
/// which is why this is all the Resume State carries.
#[derive(Deserialize, Serialize)]
struct CopilotResumeState {
    session_id: CopilotSessionId,
}

/// What a failure switching the Session's Model is reported under.
const SWITCH_CONTEXT: &str = "Copilot Model selection failed";

/// What a failure opening the Copilot Session is reported under, which is the operation Shaman asked
/// for rather than the phase of it that went wrong.
const STARTUP_CONTEXT: &str = "Copilot Session startup failed";
const RESUME_CONTEXT: &str = "Copilot Session resume failed";

/// Opens a Copilot Session on the shared harness process `handle` was granted from — resuming the
/// one the Resume State names when the Shaman Session was restored with one, and creating a fresh one
/// otherwise.
///
/// Both paths install Shaman's permission bridge before the native Session opens, so requests that
/// arrive during creation and after resume follow the fixed posture captured for this Session. Both
/// hand the Session the Broker, when this start was handed it, in the server list Copilot takes on
/// create and resume alike: a resume carries the token this start was handed, and a CLI process
/// resuming the Session connects anew with the headers the resume names
/// (docs/validation/0408-copilot-mcp-tool-timeout.md).
pub(super) async fn start_copilot_session(
    handle: SharedHarnessHandle<CopilotConnection>,
    request: ProviderSessionRequest,
    skills: CopilotSkills,
    interrupt_request_timeout: Duration,
    settings: Arc<StdMutex<CopilotSettings>>,
) -> Result<ProviderSessionConnection, ProviderError> {
    let in_force_now = *settings
        .lock()
        .expect("Copilot Settings lock is not poisoned");
    let permissions = match request.approval_posture.as_ref() {
        Some(crate::protocol::ApprovalPosture::Copilot { permissions }) => *permissions,
        _ => in_force_now.permissions,
    };
    let handle = Arc::new(handle);
    let (request_events, request_rx) = tokio::sync::mpsc::unbounded_channel();
    let (approval_events, approval_rx) = tokio::sync::mpsc::unbounded_channel();
    let local_events = request_events.clone();
    let questionnaires = Arc::new(super::questionnaire::CopilotQuestionnaires::new(
        request_events,
    ));
    let execution_directory = request.execution_directory.clone();
    let approvals = Arc::new(super::approval::CopilotApprovals::new(
        approval_events,
        permissions,
        execution_directory.clone(),
    ));
    let broker = request.broker.as_ref().map(broker_mcp_servers);
    let broker_calls = request.broker.as_ref().map(|broker| broker.calls().clone());
    let broker_note = request.broker.as_ref().map(broker_system_message);
    // Pin tool search so rollout flags don't cause every MCP tool definition to load
    // up front. Models without search still load tools eagerly. The runtime also needs
    // the `run_program` opt-in again after a cold resume.
    let session_tools = |tools: SessionToolOptions| {
        let tools = tools.with_search(ToolSearchConfig::new().with_enabled(true));
        if handle.connection().supports_programmatic_tool_calling() {
            tools.with_programmatic_tool_calling(
                ProgrammaticToolCallingConfig::new().with_enabled(true),
            )
        } else {
            tools
        }
    };
    let (context, copilot_session_id, native) = match known_session_id(request.resume_state)? {
        // A restored Shaman Session keeps the identifier its Copilot Session was created under,
        // because that is what Copilot filed the work under. A resume that fails is not an
        // invitation to start over: a Shaman Session that quietly opened an empty Copilot Session
        // would read as continuous while having forgotten everything, so the failure stands and the
        // Transcript the Session was restored with stays readable.
        Some(session_id) => {
            let mut config = ResumeSessionOptions::new(session_id.clone())
                .with_client_name(COPILOT_CLIENT_NAME)
                .with_working_directory(request.execution_directory)
                .with_events(|events| {
                    events
                        .with_streaming(true)
                        // Pinned rather than left to the CLI's default: a Subagent's deltas are
                        // its child Session's whole Transcript.
                        .with_include_sub_agent_streaming_events(true)
                })
                .with_enable_config_discovery(true)
                .with_skills(|skills| skills.with_enabled(true))
                .with_tools(session_tools)
                .with_permissions(|permissions| permissions.with_on_request(approvals.clone()))
                .with_interaction(|interaction| {
                    interaction.with_on_user_input_request(questionnaires.clone())
                });
            config.mcp.servers = broker;
            config.system_message = broker_note;
            let native = until_crash(
                &handle,
                RESUME_CONTEXT,
                handle.connection().client().resume_session(config),
            )
            .await?;
            (RESUME_CONTEXT, session_id, native)
        }
        // The SDK registers the identifier before it asks the CLI to create the Session, which is
        // what gives the Session-scoped requests the CLI may issue mid-creation somewhere to land.
        None => {
            let session_id = CopilotSessionId::new(uuid::Uuid::new_v4().to_string());
            let mut config = CreateSessionOptions::default()
                .with_session_id(session_id.clone())
                .with_client_name(COPILOT_CLIENT_NAME)
                .with_working_directory(request.execution_directory)
                .with_events(|events| {
                    events
                        .with_streaming(true)
                        // Pinned rather than left to the CLI's default: a Subagent's deltas are
                        // its child Session's whole Transcript.
                        .with_include_sub_agent_streaming_events(true)
                })
                .with_enable_config_discovery(true)
                .with_skills(|skills| skills.with_enabled(true))
                .with_tools(session_tools)
                .with_permissions(|permissions| permissions.with_on_request(approvals.clone()))
                .with_interaction(|interaction| {
                    interaction.with_on_user_input_request(questionnaires.clone())
                });
            config.mcp.servers = broker;
            config.system_message = broker_note;
            let native = until_crash(
                &handle,
                STARTUP_CONTEXT,
                handle.connection().client().create_session(config),
            )
            .await?;
            (STARTUP_CONTEXT, session_id, native)
        }
    };
    let native = Arc::new(native);
    approvals.adopt_posture(&native, permissions).await;
    let current = until_crash(&handle, context, native.rpc().model().get_current()).await?;
    let held_tier = committed_tier(&current);
    let in_force = agent_selection(current);
    let selection = match &in_force {
        Some(selection) => selection.clone(),
        None => default_selection(&handle, context).await?,
    };
    handle.connection().ensure_pricing().await;
    let subscription = native.subscribe();
    let event_drain = handle
        .connection()
        .event_checkpoint(copilot_session_id.as_str());
    let resume_state = ProviderResumeState::new(
        serde_json::to_value(CopilotResumeState {
            session_id: copilot_session_id,
        })
        .expect("Copilot Resume State serialization is infallible"),
    );

    let correlation = Arc::new(StdMutex::new(
        CopilotCorrelation::working_in(
            execution_directory.clone(),
            handle.connection().pricing(),
            selection.clone(),
        )
        .telling_broker_calls(broker_calls),
    ));
    let (events, answers) = provider_events(
        subscription,
        handle.clone(),
        event_drain,
        correlation.clone(),
        skills.clone(),
        ApprovalFeed {
            approvals: approvals.clone(),
            requests: approval_rx,
        },
        TaskRosterSource {
            native: native.clone(),
            request_timeout: interrupt_request_timeout,
        },
    );
    let question_lifecycle = questionnaires.clone();
    let approval_lifecycle = approvals.clone();
    let breakdown_capture = Arc::new(BreakdownCapture::new(
        native.clone(),
        handle.clone(),
        correlation.clone(),
        local_events.clone(),
        interrupt_request_timeout,
    ));
    let capture_on_settle = breakdown_capture.clone();
    let events = futures_util::StreamExt::inspect(events, move |event| {
        if let Ok(crate::provider::AttributedProviderEvent { attribution, event }) = event
            && matches!(
                event,
                crate::provider::ProviderEvent::TurnCompleted
                    | crate::provider::ProviderEvent::TurnInterrupted
                    | crate::provider::ProviderEvent::TurnFailed { .. }
            )
        {
            approval_lifecycle.settle(attribution);
        }
        if matches!(
            event,
            Ok(crate::provider::AttributedProviderEvent {
                attribution: crate::provider::ProviderEventAttribution::OwningSession,
                event: crate::provider::ProviderEvent::TurnCompleted
                    | crate::provider::ProviderEvent::TurnInterrupted
                    | crate::provider::ProviderEvent::TurnFailed { .. }
                    | crate::provider::ProviderEvent::CompactionCompleted { .. }
            })
        ) {
            capture_on_settle.request();
        }
        if matches!(
            event,
            Ok(crate::provider::AttributedProviderEvent {
                attribution: crate::provider::ProviderEventAttribution::OwningSession,
                event: crate::provider::ProviderEvent::TurnCompleted
                    | crate::provider::ProviderEvent::TurnInterrupted
                    | crate::provider::ProviderEvent::TurnFailed { .. }
            })
        ) || event.is_err()
        {
            question_lifecycle.cancel();
            if event.is_err() {
                approval_lifecycle.clear();
                capture_on_settle.shutdown();
            }
        }
    });
    let requests = futures_util::stream::unfold(request_rx, |mut rx| async move {
        rx.recv().await.map(|event| (event, rx))
    });
    let events = Box::pin(futures_util::stream::select(events, Box::pin(requests)));
    let interrupter = CopilotInterrupter {
        native: native.clone(),
        handle: handle.clone(),
        approvals: approvals.clone(),
        questionnaires: questionnaires.clone(),
        correlation: correlation.clone(),
        local_events: local_events.clone(),
        request_timeout: interrupt_request_timeout,
        in_flight: Arc::default(),
    };
    let session = Arc::new(CopilotSession {
        questionnaires,
        approvals,
        native,
        handle,
        correlation,
        interrupter,
        selection: StdMutex::new(SelectionInForce {
            selection: in_force,
            held_tier,
        }),
        settings,
        skills,
        execution_directory,
        interrupt_request_timeout,
        local_events,
        answers,
        breakdown_capture,
        session_models_listed: tokio::sync::OnceCell::new(),
    });
    Ok(ProviderSessionConnection::new(
        AgentIdentity {
            agent: AgentId::new(COPILOT_AGENT_ID),
            selection,
        },
        Some(resume_state),
        session,
        events,
    ))
}

/// The Copilot Session `resume_state` names, or nothing when the Shaman Session has never reached
/// Copilot. Resume State Shaman cannot read is a failure rather than a reason to start over: the
/// Session it belongs to has work behind it that opening a new Copilot Session would abandon.
fn known_session_id(
    resume_state: Option<ProviderResumeState>,
) -> Result<Option<CopilotSessionId>, ProviderError> {
    let Some(state) = resume_state else {
        return Ok(None);
    };
    let state: CopilotResumeState = serde_json::from_value(state.into_payload())
        .map_err(|error| copilot_error(format!("Copilot Resume State is invalid: {error}")))?;
    if state.session_id.is_empty() {
        return Err(copilot_error(
            "Copilot Resume State is invalid: the Copilot Session identifier was empty",
        ));
    }
    Ok(Some(state.session_id))
}

/// Runs `work` against the CLI, giving up the moment the shared harness process hosting it dies:
/// once the process is gone nothing is left to answer, so its exit is the answer.
pub(super) async fn until_crash<T>(
    handle: &SharedHarnessHandle<CopilotConnection>,
    context: &str,
    work: impl Future<Output = Result<T, copilot_sdk::Error>>,
) -> Result<T, ProviderError> {
    tokio::select! {
        biased;
        crashed = handle.crashed() => Err(copilot_error_context(context, crashed)),
        done = work => done.map_err(|error| handle.connection().failure(context, error)),
    }
}

/// The Agent Selection the Copilot Session is running under, read back from the CLI so the
/// Selection Shaman reports is the one Copilot actually resolved rather than the one Shaman guessed —
/// or nothing, for a fresh Session the CLI has resolved no Model on yet. The tier Copilot holds
/// counts only on `auto`: it keeps one while a concrete Model is selected, which that Model does
/// not run under.
fn agent_selection(current: CurrentModel) -> Option<AgentSelection> {
    let tier = committed_tier(&current);
    let model = current.model_id.filter(|model| !model.is_empty())?;
    let mut options = Vec::new();
    if let Some(effort) = current.reasoning_effort {
        options.push(model_option_selection(REASONING_EFFORT_OPTION_ID, effort));
    }
    // A tier this SDK build cannot name has no choice ID to report it under.
    if let Some(tier) = current
        .context_tier
        .filter(|tier| *tier != ContextTier::Unknown)
    {
        options.push(model_option_selection(
            CONTEXT_TIER_OPTION_ID,
            tier_id(tier),
        ));
    }
    if let Some(tier) = tier.filter(|_| model == AUTO_MODEL_ID) {
        options.push(model_option_selection(ROUTING_TIER_OPTION_ID, tier));
    }
    Some(AgentSelection {
        provider: ProviderId::new(COPILOT_PROVIDER_ID),
        model: ModelId::new(model),
        options,
    })
}

/// The tier Copilot holds committed for the Session, whichever Model is selected.
fn committed_tier(current: &CurrentModel) -> Option<String> {
    current
        .auto_tier
        .as_ref()
        .filter(|tier| **tier != AutoTier::Unknown)
        .map(|tier| tier.as_str().to_owned())
}

/// The Agent Selection a Session with no Model in force is reported under: the catalog's default,
/// which is what the first Turn will put in force when the user never chooses.
async fn default_selection(
    handle: &SharedHarnessHandle<CopilotConnection>,
    context: &str,
) -> Result<AgentSelection, ProviderError> {
    let listed = tokio::select! {
        biased;
        crashed = handle.crashed() => return Err(copilot_error_context(context, crashed)),
        listed = handle.connection().list_models() => {
            listed.map_err(|error| {
                let message = format!("{context}: {error}");
                error.reworded(message)
            })?
        }
    };
    model_descriptors(listed.models)
        .iter()
        .find(|descriptor| descriptor.is_default)
        .map(ModelDescriptor::default_agent_selection)
        .ok_or_else(|| {
            copilot_error(format!(
                "{context}: the Session reported no active Model and the catalog offers no default"
            ))
        })
}

fn model_option_selection(option: &str, choice: impl Into<String>) -> ModelOptionSelection {
    ModelOptionSelection {
        id: ModelOptionId::new(option),
        value: ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new(choice.into()),
        },
    }
}

/// The context tier `options` choose, where they choose one this SDK build can name.
pub(super) fn selected_context_tier(options: &[ModelOptionSelection]) -> Option<ContextTier> {
    options.iter().find_map(|option| match &option.value {
        ModelOptionValue::Select { choice } if option.id.as_str() == CONTEXT_TIER_OPTION_ID => {
            context_tier(choice)
        }
        _ => None,
    })
}

/// The context tier Copilot knows `choice` by, or nothing for a choice no tier this SDK build can
/// name — one Shaman could not lower back over the wire.
fn context_tier(choice: &ModelOptionChoiceId) -> Option<ContextTier> {
    match serde_json::from_value(serde_json::Value::String(choice.as_str().to_owned())) {
        Ok(ContextTier::Unknown) | Err(_) => None,
        Ok(tier) => Some(tier),
    }
}

/// `message` carrying each of a Prompt's Attachments as a blob: its bytes in base64, its type,
/// and its label as the name Copilot shows it by. A Prompt without any sends no attachment list.
fn with_blobs(message: MessageOptions, attachments: Vec<ProviderAttachment>) -> MessageOptions {
    if attachments.is_empty() {
        return message;
    }
    message.with_attachments(
        attachments
            .into_iter()
            .map(|attachment| Attachment::Blob {
                data: STANDARD.encode(&attachment.bytes),
                mime_type: attachment.mime_type,
                display_name: Some(attachment.label),
            })
            .collect(),
    )
}

/// Stops the work one Copilot Session runs: its agentic loop, whose abort stops its Subagents
/// too, and the compaction Copilot runs in the background of the Session, which that abort leaves
/// running. Every interrupt goes through it — the one a declined Approval asks for included — so
/// none leaves a compaction running, or a Turn held open on one.
#[derive(Clone)]
struct CopilotInterrupter {
    native: Arc<NativeSession>,
    handle: Arc<SharedHarnessHandle<CopilotConnection>>,
    approvals: Arc<super::approval::CopilotApprovals>,
    questionnaires: Arc<super::questionnaire::CopilotQuestionnaires>,
    correlation: Arc<StdMutex<CopilotCorrelation>>,
    local_events:
        tokio::sync::mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
    /// How long each request the interrupt makes waits for Copilot's answer.
    request_timeout: Duration,
    /// Held while an interrupt is at work.
    in_flight: Arc<tokio::sync::Mutex<()>>,
}

impl CopilotInterrupter {
    /// Stops whatever the Session runs, failing under `context` when Copilot does not.
    ///
    /// An interrupt can run while the Session goes on — the one a declined Approval asks for does
    /// — so the stretch it was for may settle on its own while Copilot answers the cancel. It is
    /// bound to that stretch, and the next Turn waits for it to resolve
    /// ([`Self::resolved`]), so nothing it still has to do reaches the Turn after.
    async fn interrupt(
        &self,
        context: &'static str,
    ) -> Result<ProviderInterruption, ProviderError> {
        let _in_flight = self.in_flight.lock().await;
        self.questionnaires.cancel();
        // A manual compaction runs no loop and is no background compaction, so it is stopped as
        // what it is, and nothing else is.
        if self
            .correlation
            .lock()
            .expect("Copilot correlation lock is not poisoned")
            .is_compacting_on_request()
        {
            return self.abort_manual_compaction(context).await;
        }
        let scope = self
            .correlation
            .lock()
            .expect("Copilot correlation lock is not poisoned")
            .begin_interrupt();
        // First, so the aborted idle has no compaction left to wait on. A cancel Copilot fails
        // stops nothing: the compaction is followed as before, and the loop left running.
        let mut cancelled = false;
        if scope.compacting {
            match self.cancel_compaction().await {
                Ok(answer) => cancelled = answer,
                Err(error) => {
                    let settled = self
                        .correlation
                        .lock()
                        .expect("Copilot correlation lock is not poisoned")
                        .cancel_failed();
                    self.settle_locally(settled);
                    return Err(error);
                }
            }
        }
        // A cancel that found nothing to cancel came too late: Copilot had already ended the
        // compaction, and its report of how, which may still be on its way, is the outcome. It is
        // waited for under the bound every request here waits under, so that it lands in the
        // Turn the compaction stood in, ahead of the idle of any abort sent below and of
        // anything of the Turn after; one that never comes leaves the compaction stopped.
        let end = self
            .correlation
            .lock()
            .expect("Copilot correlation lock is not poisoned")
            .cancel_answered(scope, cancelled);
        if let Some(end) = end
            && timeout(self.request_timeout, end.notified()).await.is_err()
        {
            self.correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .compaction_end_missing();
        }
        let remainder = self
            .correlation
            .lock()
            .expect("Copilot correlation lock is not poisoned")
            .finish_interrupt(scope, cancelled);
        // A loop that had already stopped, with only the compaction holding its Turn open, has
        // nothing left to report the Turn's end, so the Turn settles here — unless the
        // compaction had ended before the cancel reached it, and its end settles the Turn.
        self.settle_locally(remainder.settled);
        if !remainder.abort {
            self.approvals.clear();
            return Ok(if remainder.already_ended {
                ProviderInterruption::AlreadyEnded
            } else {
                ProviderInterruption::Stopped
            });
        }
        let idle = remainder.awaits_idle.then(|| {
            self.correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .expect_abort_idle()
        });
        // The Turn is Copilot's whole agentic loop, so stopping it is the whole-loop abort. The
        // Turn settles on the aborted idle that follows, not on this acknowledgement — which is
        // why an unanswered abort is bounded here rather than left to the loop to end.
        let aborted = CopilotSession::abort_native_loop(
            &self.native,
            &self.handle,
            &self.approvals,
            self.request_timeout,
            context,
        )
        .await;
        // An abort for Subagents working past a stopped loop, or for the run a steer Copilot has
        // not taken up is to begin, settles that loop's Turn with the idle it ends in, which the
        // interrupt holds the next Turn back for: carried ahead of the next Turn's work, it cannot
        // land there. An abort that failed, or ended in no idle within the bound every request
        // here waits under, leaves the Turn to settle here instead.
        if let Some(idle) = idle {
            let carried =
                aborted.is_ok() && timeout(self.request_timeout, idle.notified()).await.is_ok();
            if !carried {
                let settled = self
                    .correlation
                    .lock()
                    .expect("Copilot correlation lock is not poisoned")
                    .abort_idle_missing(scope);
                self.settle_locally(settled);
            }
        }
        aborted.map(|()| ProviderInterruption::Stopped)
    }

    /// Waits for an interrupt still at work to resolve, holding off the next one while the caller
    /// keeps the guard: a Turn begun under it is safe from whatever the interrupt before it still
    /// had to stop.
    async fn resolved(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.in_flight.lock().await
    }

    fn settle_locally(&self, settled: Vec<AttributedProviderEvent>) {
        for event in settled {
            let _ = self.local_events.send(Ok(event));
        }
    }

    /// Aborts the manual compaction Copilot runs for `session.history.compact`
    /// (`session.history.abortManualCompaction`), bounded like an interrupt. Copilot then fails
    /// the compaction and the request as cancelled, which is the stop Shaman asked for. An abort that
    /// finds nothing running stopped nothing: the compaction had already ended, a failure
    /// included, and its answer settles its Turn as it ended.
    async fn abort_manual_compaction(
        &self,
        context: &'static str,
    ) -> Result<ProviderInterruption, ProviderError> {
        let history = self.native.rpc().history();
        let abort = until_crash(&self.handle, context, history.abort_manual_compaction());
        let aborted = match timeout(self.request_timeout, abort).await {
            Ok(answered) => answered?.aborted,
            Err(_) => {
                return Err(copilot_error(format!(
                    "{context}: {COPILOT_HARNESS_NAME} timed out handling \
                     `session.history.abortManualCompaction`"
                )));
            }
        };
        self.correlation
            .lock()
            .expect("Copilot correlation lock is not poisoned")
            .manual_compaction_aborted(aborted);
        Ok(if aborted {
            ProviderInterruption::Stopped
        } else {
            ProviderInterruption::AlreadyEnded
        })
    }

    /// Cancels the compaction Copilot is running in the background of the Session
    /// (`session.history.cancelBackgroundCompaction`), bounded like an interrupt, answering whether
    /// Copilot found it still running to cancel. Finding nothing means the compaction had already
    /// ended, its end on its way or already read.
    async fn cancel_compaction(&self) -> Result<bool, ProviderError> {
        const CONTEXT: &str = "Copilot compaction cancel failed";
        let history = self.native.rpc().history();
        let cancel = until_crash(
            &self.handle,
            CONTEXT,
            history.cancel_background_compaction(),
        );
        match timeout(self.request_timeout, cancel).await {
            Ok(answered) => answered.map(|answer| answer.cancelled),
            Err(_) => Err(copilot_error(format!(
                "{CONTEXT}: {COPILOT_HARNESS_NAME} timed out handling \
                 `session.history.cancelBackgroundCompaction`"
            ))),
        }
    }
}

/// What Shaman holds to be in force on the Copilot Session.
struct SelectionInForce {
    /// Nothing until the CLI has resolved a Model.
    selection: Option<AgentSelection>,
    /// The tier Copilot holds, which it keeps while a concrete Model is selected and takes back up
    /// on a switch to `auto` that names none.
    held_tier: Option<String>,
}

impl SelectionInForce {
    /// `selection` is in force now. It says what tier Copilot holds only on `auto`.
    fn adopt(&mut self, selection: AgentSelection) {
        if selection.model.as_str() == AUTO_MODEL_ID {
            self.held_tier = selection.routing_tier().map(ToString::to_string);
        }
        self.selection = Some(selection);
    }
}

/// A Selection as far as it could be put in force, and what the reader is told where that is short
/// of what was asked.
struct AppliedSelection {
    selection: AgentSelection,
    why: Option<String>,
}

/// A steer admitted into the running stretch whose send Copilot has yet to answer. The answer goes
/// on the timeline, which waits on the steer until then; a steer whose send was given up without
/// one answers that there is nothing to wait on, so the Turn it joined is not held for good.
struct UnansweredSteer<'a> {
    answers: &'a TimelineAnswers,
    admission: Option<SteerAdmission>,
}

impl UnansweredSteer<'_> {
    /// Puts Copilot's answer on the timeline: the id it accepted the message under, or `None`
    /// where the send failed.
    fn answer(&mut self, accepted: Option<String>) {
        if let Some(admission) = self.admission.take() {
            self.answers.steer(admission, accepted);
        }
    }
}

impl Drop for UnansweredSteer<'_> {
    fn drop(&mut self) {
        self.answer(None);
    }
}

struct CopilotSession {
    questionnaires: Arc<super::questionnaire::CopilotQuestionnaires>,
    approvals: Arc<super::approval::CopilotApprovals>,
    native: Arc<NativeSession>,
    handle: Arc<SharedHarnessHandle<CopilotConnection>>,
    correlation: Arc<StdMutex<CopilotCorrelation>>,
    interrupter: CopilotInterrupter,
    /// The Agent Selection in force on the Copilot Session, which the next Turn switches away from
    /// when it was selected under a different one.
    selection: StdMutex<SelectionInForce>,
    /// The Settings in force, read as each Turn begins for whether Routing Tiers are still on offer.
    settings: Arc<StdMutex<CopilotSettings>>,
    /// Whether the CLI has been asked for this Session's own Model catalog, which it judges a
    /// Model switch against: see [`CopilotSession::apply_selection`].
    session_models_listed: tokio::sync::OnceCell<()>,
    skills: CopilotSkills,
    execution_directory: PathBuf,
    /// How long an interrupt waits for Copilot to acknowledge it before giving up.
    interrupt_request_timeout: Duration,
    /// Where what this Session stopped settles, on the Session's own event stream, when Copilot's
    /// timeline will report nothing of it: a Watch whose shell it cancelled, and a Turn whose loop
    /// had stopped before the interrupt cancelled the compaction holding it open.
    local_events:
        tokio::sync::mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
    /// Where Copilot's answers to a manual compaction and to a steer join the Session's timeline.
    answers: TimelineAnswers,
    /// Captures a best-effort Context Breakdown after each owning Turn or Compaction settles so
    /// the Session keeps its last measured breakdown across restarts.
    breakdown_capture: Arc<BreakdownCapture>,
}

struct BreakdownCapture {
    native: Arc<NativeSession>,
    handle: Arc<SharedHarnessHandle<CopilotConnection>>,
    correlation: Arc<StdMutex<CopilotCorrelation>>,
    events: tokio::sync::mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
    request_timeout: Duration,
    state: StdMutex<BreakdownCaptureState>,
}

#[derive(Default)]
struct BreakdownCaptureState {
    turn_id: Option<crate::protocol::TurnId>,
    sequence: u64,
    in_flight: Option<tokio::task::AbortHandle>,
    shutdown: bool,
}

impl BreakdownCapture {
    fn new(
        native: Arc<NativeSession>,
        handle: Arc<SharedHarnessHandle<CopilotConnection>>,
        correlation: Arc<StdMutex<CopilotCorrelation>>,
        events: tokio::sync::mpsc::UnboundedSender<Result<AttributedProviderEvent, ProviderError>>,
        request_timeout: Duration,
    ) -> Self {
        Self {
            native,
            handle,
            correlation,
            events,
            request_timeout,
            state: StdMutex::new(BreakdownCaptureState::default()),
        }
    }

    fn begin_turn(&self, turn_id: crate::protocol::TurnId) {
        let mut state = self
            .state
            .lock()
            .expect("Copilot breakdown capture lock is not poisoned");
        state.turn_id = Some(turn_id);
        if let Some(previous) = state.in_flight.take() {
            previous.abort();
        }
    }

    fn request(&self) {
        let mut state = self
            .state
            .lock()
            .expect("Copilot breakdown capture lock is not poisoned");
        if state.shutdown {
            return;
        }
        if let Some(previous) = state.in_flight.take() {
            previous.abort();
        }
        state.sequence += 1;
        let sequence = state.sequence;
        let turn_id = state.turn_id;
        let native = self.native.clone();
        let handle = self.handle.clone();
        let correlation = self.correlation.clone();
        let events = self.events.clone();
        let request_timeout = self.request_timeout;
        let task = tokio::spawn(async move {
            if let Ok(breakdown) =
                read_context_breakdown(&native, &handle, &correlation, request_timeout).await
            {
                let _ = events.send(Ok(AttributedProviderEvent {
                    attribution: crate::provider::ProviderEventAttribution::OwningSession,
                    event: crate::provider::ProviderEvent::ContextBreakdown {
                        report: crate::provider::ContextBreakdownReport {
                            turn_id,
                            sequence,
                            breakdown,
                        },
                    },
                }));
            }
        });
        state.in_flight = Some(task.abort_handle());
    }

    fn shutdown(&self) {
        let mut state = self
            .state
            .lock()
            .expect("Copilot breakdown capture lock is not poisoned");
        state.shutdown = true;
        if let Some(previous) = state.in_flight.take() {
            previous.abort();
        }
    }
}

async fn read_context_breakdown(
    native: &NativeSession,
    handle: &SharedHarnessHandle<CopilotConnection>,
    correlation: &StdMutex<CopilotCorrelation>,
    request_timeout: Duration,
) -> Result<crate::protocol::ContextBreakdown, ProviderError> {
    const CONTEXT: &str = "Copilot Context Breakdown failed";
    let rpc = native.rpc();
    let metadata = rpc.metadata();
    let read = until_crash(handle, CONTEXT, metadata.get_context_attribution());
    let result = timeout(request_timeout, read).await.map_err(|_| {
        copilot_error(format!(
            "{CONTEXT}: {COPILOT_HARNESS_NAME} timed out handling \
             `session.metadata.getContextAttribution`"
        ))
    })??;
    let attribution = result.context_attribution.ok_or_else(|| {
        copilot_error(format!(
            "{CONTEXT}: Copilot has not measured this Session's context yet"
        ))
    })?;
    let window = correlation
        .lock()
        .expect("Copilot correlation lock is not poisoned")
        .served_window();
    super::context::context_breakdown(&attribution, window)
}

impl CopilotSession {
    async fn abort_native_loop(
        native: &NativeSession,
        handle: &SharedHarnessHandle<CopilotConnection>,
        approvals: &super::approval::CopilotApprovals,
        request_timeout: Duration,
        context: &'static str,
    ) -> Result<(), ProviderError> {
        let aborted = until_crash(handle, context, native.abort());
        let result = match timeout(request_timeout, aborted).await {
            Ok(aborted) => aborted,
            Err(_) => Err(copilot_error(format!(
                "{context}: {COPILOT_HARNESS_NAME} timed out handling `session.abort`"
            ))),
        };
        if result.is_ok() {
            approvals.clear();
        }
        result
    }

    /// Cancels one background shell through the Session's task roster, by the identity the roster
    /// listed it under, bounded like an interrupt. Copilot answering that it did not cancel the
    /// shell is a refusal: the shell runs on.
    async fn cancel_shell(&self, shell: &str) -> Result<(), ProviderError> {
        const CONTEXT: &str = "Copilot Watch stop failed";
        let tasks = self.native.rpc().tasks();
        let cancel = until_crash(
            &self.handle,
            CONTEXT,
            tasks.cancel(TasksCancelRequest {
                id: shell.to_owned(),
            }),
        );
        match timeout(self.interrupt_request_timeout, cancel).await {
            Ok(Ok(result)) if result.cancelled => Ok(()),
            Ok(Ok(_)) => Err(copilot_error(format!(
                "{CONTEXT}: Copilot declined to cancel background shell `{shell}`"
            ))),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(copilot_error(format!(
                "{CONTEXT}: {COPILOT_HARNESS_NAME} timed out handling `session.tasks.cancel`"
            ))),
        }
    }

    /// Fails unless a Turn is running for `operation` to act on. Copilot takes the live-Turn
    /// operations as Session-level requests, so nothing about them says which Turn they meant:
    /// delivered with no Turn running, an interrupt would stop whatever the Session picked up
    /// next. A steer makes the same check in the step that joins it to the Turn
    /// ([`CopilotCorrelation::admit_steer`]).
    fn require_running_turn(&self, operation: &str) -> Result<(), ProviderError> {
        if self
            .correlation
            .lock()
            .expect("Copilot correlation lock is not poisoned")
            .is_turn_running()
        {
            return Ok(());
        }
        Err(copilot_error(format!(
            "Copilot has no active Turn to {operation}"
        )))
    }

    /// `requested` as this Session is asked to run it, and what the reader is told of any Routing
    /// Tier it is not. Copilot would take a tier whatever the Setting says, so with the Setting off
    /// it is Shaman that asks for none: a user who turned it off has said to stop spending on
    /// tiers (ADR 0070).
    fn selection_on_offer(&self, requested: &AgentSelection) -> AppliedSelection {
        let as_asked = || AppliedSelection {
            selection: requested.clone(),
            why: None,
        };
        let Some(tier) = requested.routing_tier() else {
            return as_asked();
        };
        let tiers_on = self
            .settings
            .lock()
            .expect("Copilot Settings lock is not poisoned")
            .fusion_tiers;
        if tiers_on {
            return as_asked();
        }
        AppliedSelection {
            selection: requested.clone().without_routing_tier(),
            why: Some(format!(
                "Copilot's Routing Tiers are turned off, so this Session runs on plain Auto \
                 rather than Routing Tier `{tier}`."
            )),
        }
    }

    /// Puts `requested` in force on the Copilot Session as far as Copilot will have it, doing
    /// nothing when it already is, and answers with what is in force now.
    async fn apply_selection(
        &self,
        requested: &AgentSelection,
    ) -> Result<AppliedSelection, ProviderError> {
        let on_offer = self.selection_on_offer(requested);
        let wanted = &on_offer.selection;
        let held_tier = {
            let mut in_force = self
                .selection
                .lock()
                .expect("Copilot Agent Selection lock is not poisoned");
            // A change Copilot refused as the last Turn claimed it left the old tier in force, so
            // asking for that change again is not asking for what is in force.
            if let Some(corrected) = self
                .correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .take_tier_correction()
            {
                in_force.adopt(corrected);
            }
            if in_force.selection.as_ref() == Some(wanted) {
                return Ok(on_offer);
            }
            in_force.held_tier.clone()
        };
        let mut options = lower_selection_options(wanted)?;
        // Copilot takes a Fusion tier by the name its own CLI does, and deprecates the routing ID a
        // Selection names it under, so a tier its catalog named is asked for by that name. One it
        // gave none, or none this build can say, is still asked for by its ID.
        if let Some(AutoTierPreference::Tier(tier)) = &options.auto_tier
            && let Some(fusion) = self.handle.connection().fusion_tier(tier.as_str())
        {
            options.auto_tier = Some(AutoTierPreference::Fusion(fusion));
        }
        // A switch to `auto` naming no tier takes back up the one Copilot holds, which would have
        // a Selection naming none run on it.
        let clearing = wanted.model.as_str() == AUTO_MODEL_ID
            && options.auto_tier.is_none()
            && held_tier.is_some();
        if clearing {
            options.auto_tier = Some(AutoTierPreference::Reset);
        }
        // The CLI judges a switch's reasoning effort against the catalog it has resolved for this
        // Session, and resolves that catalog only when asked for it: switched before then, it
        // refuses every effort as unsupported — `none` on a Model whose own listing offers it
        // included — where the same switch once the Session's Models have been listed goes
        // through and runs (CLI 1.0.88; docs/validation/copilot-cold-switch-effort.md). Its
        // own hosts list first, so list once here, before the first switch. Nothing in the answer
        // is needed: the catalog Shaman offers from is the flat one, and a CLI that cannot list is
        // left to judge the switch as it will.
        self.session_models_listed
            .get_or_init(|| async {
                if let Err(error) = until_crash(
                    &self.handle,
                    "Copilot Session Model listing failed",
                    self.native.rpc().model().list(),
                )
                .await
                {
                    tracing::debug!(
                        %error,
                        "Copilot did not list this Session's Models before its Model switch"
                    );
                }
            })
            .await;
        let switched = tokio::select! {
            biased;
            crashed = self.handle.crashed() => {
                return Err(copilot_error_context(SWITCH_CONTEXT, crashed));
            }
            done = self.native.set_model(wanted.model.as_str(), Some(options.clone())) => done,
        };
        let applied = match switched {
            Ok(()) => on_offer,
            Err(error) if wanted.routing_tier().is_some() && error.rpc_code().is_some() => {
                options.auto_tier = None;
                self.tier_refused_at_once(on_offer.selection, options, &error, held_tier)
                    .await?
            }
            Err(error) => return Err(self.handle.connection().failure(SWITCH_CONTEXT, error)),
        };
        self.selection
            .lock()
            .expect("Copilot Agent Selection lock is not poisoned")
            .adopt(applied.selection.clone());
        Ok(applied)
    }

    /// Copilot refused the tier `wanted` names outright, as it does one it does not know, leaving
    /// the Session as it was. The Turn goes on all the same, on `auto` under whatever tier Copilot
    /// holds, as it says when asked.
    async fn tier_refused_at_once(
        &self,
        wanted: AgentSelection,
        without_the_tier: SetModelOptions,
        refusal: &copilot_sdk::Error,
        held_tier: Option<String>,
    ) -> Result<AppliedSelection, ProviderError> {
        let refused = wanted
            .routing_tier()
            .map_or_else(String::new, ToString::to_string);
        until_crash(
            &self.handle,
            SWITCH_CONTEXT,
            self.native
                .set_model(wanted.model.as_str(), Some(without_the_tier)),
        )
        .await?;
        let current = self.native.rpc().model();
        let held_tier = match until_crash(&self.handle, SWITCH_CONTEXT, current.get_current()).await
        {
            Ok(current) => committed_tier(&current),
            Err(_) => held_tier,
        };
        // Only `auto` runs under the tier Copilot holds, and a Selection stored by an older build
        // can still name one on a concrete Model.
        let held_tier = held_tier.filter(|_| wanted.model.as_str() == AUTO_MODEL_ID);
        let running = match &held_tier {
            None if wanted.model.as_str() != AUTO_MODEL_ID => format!("Model `{}`", wanted.model),
            tier => running_on(tier.as_deref()),
        };
        let mut selection = wanted.without_routing_tier();
        selection
            .options
            .extend(held_tier.map(|tier| model_option_selection(ROUTING_TIER_OPTION_ID, tier)));
        let said = refusal.message().map_or_else(
            || refusal.to_string(),
            |message| concise_remote_message(message, COPILOT_FAILURE_FALLBACK),
        );
        let why = format!(
            "Copilot refused Routing Tier `{refused}`: {}. This Turn runs on {running}.",
            said.trim_end_matches('.'),
        );
        Ok(AppliedSelection {
            selection,
            why: Some(why),
        })
    }
}

/// What a reader is told a Turn runs on, given the tier Copilot holds.
pub(super) fn running_on(tier: Option<&str>) -> String {
    tier.map_or_else(
        || "plain Auto".to_owned(),
        |tier| format!("Routing Tier `{tier}`"),
    )
}

/// Asks Copilot to compact the Session's context now (`session.history.compact`, triggered as
/// manual, with the user's `instructions` for the summary as its `customInstructions` where there
/// are any) and reads its answer: whether it compacted, and if not, why — Copilot's own words where
/// it failed the request, which is how it reports a compaction an abort cancelled.
async fn compact_on_request(
    native: &NativeSession,
    handle: &SharedHarnessHandle<CopilotConnection>,
    instructions: Option<String>,
) -> ManualCompactionAnswer {
    const CONTEXT: &str = "Copilot compaction failed";
    let request = HistoryCompactRequest {
        trigger: Some(HistoryCompactRequestTrigger::Manual),
        custom_instructions: instructions,
        ..HistoryCompactRequest::default()
    };
    let rpc = native.rpc();
    let history = rpc.history();
    let answered = tokio::select! {
        biased;
        crashed = handle.crashed() => Err((copilot_error_context(CONTEXT, crashed).to_string(), false)),
        answered = history.compact_with_params(request) => {
            answered.map_err(|error| match error.message() {
                Some(message) if error.rpc_code().is_some() => (
                    concise_remote_message(message, COPILOT_FAILURE_FALLBACK),
                    error.rpc_code().is_some_and(rejects_the_request),
                ),
                _ => (handle.connection().failure(CONTEXT, error).to_string(), false),
            })
        }
    };
    match answered {
        Ok(compacted) if compacted.success => ManualCompactionAnswer::Compacted {
            summary: compacted.summary_content,
        },
        Ok(_) => ManualCompactionAnswer::NotCompacted {
            error: None,
            rejected: false,
        },
        Err((error, rejected)) => ManualCompactionAnswer::NotCompacted {
            error: Some(error),
            rejected,
        },
    }
}

/// Whether a JSON-RPC error code says the CLI rejected a request as one it could not take — no
/// such method, a malformed request, or parameters it could not read — before running any of it.
/// Any other failure may come from work the request began.
fn rejects_the_request(code: i32) -> bool {
    matches!(code, -32602..=-32600)
}

/// The Model Options an Agent Selection carries, in the shape Copilot takes them — which is the
/// same shape whether they are put in force by switching a running Session onto them or by opening
/// a Session under them, as an Errand does.
pub(super) fn lower_selection_options(
    selection: &AgentSelection,
) -> Result<SetModelOptions, ProviderError> {
    let mut lowered = SetModelOptions::default();
    for option in &selection.options {
        let ModelOptionValue::Select { choice } = &option.value else {
            return Err(ProviderError::selection_rejected(format!(
                "Copilot does not support toggle Model Option `{}`",
                option.id
            )));
        };
        match option.id.as_str() {
            REASONING_EFFORT_OPTION_ID if lowered.reasoning_effort.is_none() => {
                lowered.reasoning_effort = Some(choice.as_str().to_owned());
            }
            CONTEXT_TIER_OPTION_ID if lowered.context_tier.is_none() => {
                lowered.context_tier = Some(context_tier(choice).ok_or_else(|| {
                    ProviderError::selection_rejected(format!(
                        "Copilot does not offer context tier `{choice}`"
                    ))
                })?);
            }
            ROUTING_TIER_OPTION_ID if lowered.auto_tier.is_none() => {
                let tier = serde_json::from_value(serde_json::Value::String(choice.to_string()))
                    .map_err(|error| {
                        ProviderError::selection_rejected(format!(
                            "Copilot cannot be asked for Routing Tier `{choice}`: {error}"
                        ))
                    })?;
                lowered.auto_tier = Some(AutoTierPreference::Tier(tier));
            }
            REASONING_EFFORT_OPTION_ID | CONTEXT_TIER_OPTION_ID | ROUTING_TIER_OPTION_ID => {
                return Err(ProviderError::selection_rejected(format!(
                    "Copilot Model Option `{}` was selected more than once",
                    option.id
                )));
            }
            _ => {
                return Err(ProviderError::selection_rejected(format!(
                    "Copilot does not support Model Option `{}`",
                    option.id
                )));
            }
        }
    }
    Ok(lowered)
}

impl ProviderSession for CopilotSession {
    fn update_approval_posture(
        &self,
        posture: crate::protocol::ApprovalPosture,
        _has_active_work: bool,
    ) -> ProviderFuture<'_, crate::provider::ProviderPostureApplication> {
        Box::pin(async move {
            let crate::protocol::ApprovalPosture::Copilot { permissions } = posture else {
                return Err(copilot_error(
                    "Approval Posture belongs to another Provider",
                ));
            };
            self.approvals
                .adopt_posture(&self.native, permissions)
                .await;
            Ok(crate::provider::ProviderPostureApplication::Applied)
        })
    }

    fn submit_decision(
        &self,
        id: crate::protocol::ApprovalId,
        decision: Decision,
    ) -> ProviderFuture<'_, crate::provider::ProviderDecisionDelivery> {
        Box::pin(async move {
            let delivery = self.approvals.submit(&self.native, id, decision).await?;
            let interrupter = self.interrupter.clone();
            Ok(crate::provider::ProviderDecisionDelivery::with_follow_up(
                Box::pin(async move {
                    drop(delivery.settlement);
                    if decision != Decision::DeclineAndInterrupt {
                        return Ok(());
                    }
                    interrupter
                        .interrupt("Copilot Turn interruption failed")
                        .await
                        .map(|_| ())
                }),
            ))
        })
    }
    fn submit_questionnaire(
        &self,
        id: crate::protocol::QuestionnaireId,
        submission: crate::protocol::QuestionnaireSubmission,
    ) -> ProviderFuture<'_, crate::provider::ProviderQuestionnaireDelivery> {
        Box::pin(async move {
            self.require_running_turn("answer")?;
            self.questionnaires.submit(id, submission)?;
            Ok(crate::provider::ProviderQuestionnaireDelivery::complete())
        })
    }

    fn start_turn(&self, input: ProviderTurnInput) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            if let Some(crate::protocol::ApprovalPosture::Copilot { permissions }) =
                input.approval_posture.as_ref()
            {
                self.approvals
                    .adopt_posture(&self.native, *permissions)
                    .await;
            }
            // The interrupt still at work on the Turn before must stop nothing of this one.
            let resolved = self.interrupter.resolved().await;
            self.breakdown_capture.begin_turn(input.turn_id);
            self.correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .begin_turn()?;
            drop(resolved);
            let started = async {
                let applied = self.apply_selection(&input.selection).await?;
                if let Some(why) = applied.why {
                    let _ = self.local_events.send(Ok(AttributedProviderEvent {
                        attribution: crate::provider::ProviderEventAttribution::OwningSession,
                        event: crate::provider::ProviderEvent::AgentSelectionCorrected {
                            selection: applied.selection.clone(),
                            why,
                        },
                    }));
                }
                // A Turn the Subagent Reports alone begin — the Continuation
                // a Report wakes — is sent in immediate mode, so a loop
                // Copilot is running on its own takes the Reports at once
                // rather than after it stops (ADR 0035). A Prompt keeps the
                // default delivery it always had, the Reports at its head.
                let reports_alone = input.input.prompt.is_none();
                let message = input
                    .input
                    .lower("Copilot", MessageOptions::new, async |mut prompt, head| {
                        let attachments = std::mem::take(&mut prompt.attachments);
                        let text = headed_text(
                            head,
                            self.skills
                                .expand(
                                    &self.handle,
                                    &self.execution_directory,
                                    &self.native,
                                    crate::protocol::SkillPromptDelivery::Initial,
                                    prompt,
                                )
                                .await?,
                        );
                        Ok(with_blobs(MessageOptions::new(text), attachments))
                    })
                    .await?;
                let message = if reports_alone {
                    message.with_mode(DeliveryMode::Immediate)
                } else {
                    message
                };
                self.correlation
                    .lock()
                    .expect("Copilot correlation lock is not poisoned")
                    .context_prompt_ready(input.turn_id, applied.selection);
                until_crash(
                    &self.handle,
                    "Copilot Turn startup failed",
                    self.native.send(message),
                )
                .await
                .map(|_message_id| ())
            }
            .await;
            if started.is_err() {
                self.correlation
                    .lock()
                    .expect("Copilot correlation lock is not poisoned")
                    .abandon_turn();
            }
            started
        })
    }

    fn context_breakdown(&self) -> ProviderFuture<'_, crate::protocol::ContextBreakdown> {
        Box::pin(async move {
            read_context_breakdown(
                &self.native,
                &self.handle,
                &self.correlation,
                self.interrupt_request_timeout,
            )
            .await
        })
    }

    /// Copilot compacts a Session on request with `session.history.compact`, triggered as manual
    /// and handed the user's instructions as its `customInstructions` where there are any, which
    /// runs no stretch of the loop and reports no turn: Shaman opens the Turn the compaction
    /// runs in, and Copilot's answer to the request settles it once the compaction's own reports
    /// are in. The request is answered only once the compaction ends, so it is left running while
    /// the Session goes on, and its answer joins the Session's timeline. Copilot would take a
    /// compaction mid-Turn, report success and lose it; Shaman asks only while the Session is idle,
    /// and while Copilot owes no report of an earlier one.
    fn compact(&self, input: ProviderCompactionInput) -> ProviderFuture<'_, AgentSelection> {
        Box::pin(async move {
            // The interrupt still at work on the Turn before must stop nothing of this one.
            let resolved = self.interrupter.resolved().await;
            self.breakdown_capture.begin_turn(input.turn_id);
            self.correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .begin_manual_compaction(input.turn_id)?;
            drop(resolved);
            // The compaction runs under the Turn's Agent Selection, as a Prompt's would, as far as
            // Copilot will have it. Whatever it would not have is told by the next Turn to ask.
            let selection = match self.apply_selection(&input.selection).await {
                Ok(applied) => applied.selection,
                Err(error) => {
                    self.correlation
                        .lock()
                        .expect("Copilot correlation lock is not poisoned")
                        .abandon_turn();
                    return Err(error);
                }
            };
            self.correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .context_prompt_ready(input.turn_id, selection.clone());
            let native = self.native.clone();
            let handle = self.handle.clone();
            let answers = self.answers.clone();
            let bound = self.interrupt_request_timeout;
            let turn_id = input.turn_id;
            let instructions = input.instructions;
            tokio::spawn(async move {
                let answer = compact_on_request(&native, &handle, instructions).await;
                answers.answer(turn_id, answer, bound).await;
            });
            Ok(selection)
        })
    }

    fn steer_turn(&self, input: ProviderSteerInput) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            let message = input
                .input
                .lower("Copilot", MessageOptions::new, async |mut prompt, head| {
                    let attachments = std::mem::take(&mut prompt.attachments);
                    let text = headed_text(
                        head,
                        self.skills
                            .expand(
                                &self.handle,
                                &self.execution_directory,
                                &self.native,
                                crate::protocol::SkillPromptDelivery::Steer,
                                prompt,
                            )
                            .await?,
                    );
                    Ok(with_blobs(MessageOptions::new(text), attachments))
                })
                .await?;
            // Immediate delivery injects the Prompt — its images among it — into the loop already
            // running, where Copilot's default would hold it back and run it as a Turn of its own
            // once this one stopped.
            //
            // Nothing here names the Turn being steered, because Copilot's send does not take one,
            // and Copilot never refuses a steer: one that reaches it after its loop has stopped
            // begins a run of its own a moment after the idle. Codex pins its steer to the Turn it
            // meant and lets the Provider reject a stale one. Here the check that a Turn runs and
            // the steer's joining it are one step, and from that step the Turn waits on the steer
            // until Copilot takes it up, which it reports by the id its answer names, so that run
            // is the Turn's. A steer refused at that step was never sent.
            let admission = self
                .correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .admit_steer()?;
            let mut unanswered = UnansweredSteer {
                answers: &self.answers,
                admission: Some(admission),
            };
            let sent = until_crash(
                &self.handle,
                "Copilot Turn steering failed",
                self.native.send(message.with_mode(DeliveryMode::Immediate)),
            )
            .await;
            unanswered.answer(sent.as_ref().ok().cloned());
            sent.map(|_message_id| ())
        })
    }

    fn interrupt_turn(&self) -> ProviderFuture<'_, ProviderInterruption> {
        Box::pin(async move {
            self.require_running_turn("interrupt")?;
            self.interrupter
                .interrupt("Copilot Turn interruption failed")
                .await
        })
    }

    fn stop_subagents(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            // Copilot addresses no single subagent, so stopping the Session's
            // late-running delegations is the same whole-loop abort an
            // interrupt is — with the Turn already settled, the loop holds
            // nothing else to lose. Deliberately not gated on a running Turn,
            // because this is exactly the stop that arrives after one. No
            // compaction runs in a Continuation this stop reaches: Copilot
            // owns any it compacts in, which an interrupt stops instead.
            self.correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .sending_abort();
            Self::abort_native_loop(
                &self.native,
                &self.handle,
                &self.approvals,
                self.interrupt_request_timeout,
                "Copilot Subagent stop failed",
            )
            .await
        })
    }

    /// Stops the background shells the Watches name through the Session's task roster
    /// (`session.tasks.cancel`, by the shell identity the roster listed it under) — the stop
    /// Copilot's own task view offers a background shell, attached or detached — without touching
    /// the loop, which runs nothing while the Session is only Monitoring. Every shell Copilot
    /// confirms cancelling settles as stopped on the event stream. One Copilot declines to cancel
    /// — it cannot signal a detached shell whose process identity it never learned — is left
    /// running and its Watch live, and the stop reports the refusal.
    fn stop_watches(&self, watches: Vec<ProviderWatchId>) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            let shells = self
                .correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .live_watches(&watches);
            let cancelled =
                futures_util::future::join_all(shells.iter().map(|shell| self.cancel_shell(shell)))
                    .await;
            let mut stopped = Vec::new();
            let mut failure = None;
            for (shell, cancelled) in shells.into_iter().zip(cancelled) {
                match cancelled {
                    Ok(()) => stopped.push(shell),
                    Err(error) => failure = Some(error),
                }
            }
            let settled = self
                .correlation
                .lock()
                .expect("Copilot correlation lock is not poisoned")
                .project_watches_stopped(&stopped);
            for event in settled {
                let _ = self.local_events.send(Ok(event));
            }
            failure.map_or(Ok(()), Err)
        })
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async move {
            // The harness process is the runtime's and hosts every other Copilot Session, so a
            // Session that is done with it lets go of its own event loop and leaves the process
            // running. Copilot keeps its own Session on disk, which is what a later resume of the
            // Shaman Session picks back up.
            self.questionnaires.cancel();
            // A Route's phase carries on after its Session disconnects, spending as it goes, so
            // one still running is stopped first. A Session with none has nothing to wait for.
            let route_running = {
                let mut correlation = self
                    .correlation
                    .lock()
                    .expect("Copilot correlation lock is not poisoned");
                let running = correlation.is_route_running();
                if running {
                    correlation.sending_abort();
                }
                running
            };
            if route_running
                && let Err(error) = Self::abort_native_loop(
                    &self.native,
                    &self.handle,
                    &self.approvals,
                    self.interrupt_request_timeout,
                    "Copilot Route stop failed",
                )
                .await
            {
                tracing::warn!("{error}");
            }
            self.breakdown_capture.shutdown();
            self.native.stop_event_loop().await;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use copilot_sdk::{rpc::CurrentModel, session_events::AutoTier};

    use super::{CopilotSessionId, agent_selection, known_session_id, lower_selection_options};
    use crate::{
        protocol::{AgentSelection, ModelId, ProviderId, ROUTING_TIER_OPTION_ID},
        provider::ProviderResumeState,
    };

    fn current(model: &str, tier: Option<AutoTier>) -> CurrentModel {
        CurrentModel {
            model_id: Some(model.to_owned()),
            auto_tier: tier,
            ..CurrentModel::default()
        }
    }

    fn named_tier(selection: &AgentSelection) -> Option<String> {
        selection.routing_tier().map(ToString::to_string)
    }

    #[test]
    fn the_selection_reported_names_the_tier_copilot_holds_only_on_auto() {
        let on_auto = agent_selection(current(
            "auto",
            Some(AutoTier::Custom("hydrafusion".to_owned())),
        ))
        .expect("a Model is in force");
        assert_eq!(named_tier(&on_auto), Some("hydrafusion".to_owned()));

        let concrete = agent_selection(current(
            "gpt-6-luna",
            Some(AutoTier::Custom("hydrafusion".to_owned())),
        ))
        .expect("a Model is in force");
        assert_eq!(
            named_tier(&concrete),
            None,
            "Copilot keeps it while a concrete Model is selected, which does not run under it"
        );

        let plain = agent_selection(current("auto", None)).expect("a Model is in force");
        assert_eq!(named_tier(&plain), None);
        let unreadable =
            agent_selection(current("auto", Some(AutoTier::Unknown))).expect("a Model is in force");
        assert_eq!(named_tier(&unreadable), None);
    }

    #[test]
    fn a_routing_tier_lowers_to_the_preference_copilot_is_told_at_a_switch() {
        let selection = AgentSelection {
            provider: ProviderId::new("copilot"),
            model: ModelId::new("auto"),
            options: vec![crate::protocol::ModelOptionSelection {
                id: crate::protocol::ModelOptionId::new(ROUTING_TIER_OPTION_ID),
                value: crate::protocol::ModelOptionValue::Select {
                    choice: crate::protocol::ModelOptionChoiceId::new("hydrafusion"),
                },
            }],
        };
        assert_eq!(
            lower_selection_options(&selection)
                .expect("a tier lowers")
                .auto_tier,
            Some(copilot_sdk::types::AutoTierPreference::Tier(
                AutoTier::Custom("hydrafusion".to_owned())
            ))
        );
        let mut twice = selection.clone();
        twice.options.extend(selection.options.clone());
        assert!(lower_selection_options(&twice).is_err());
    }

    #[test]
    fn a_session_that_never_reached_copilot_opens_a_new_copilot_session() {
        assert_eq!(
            known_session_id(None).expect("no Resume State is not a failure"),
            None
        );
    }

    #[test]
    fn the_copilot_session_identifier_survives_a_round_trip_through_resume_state() {
        let state = ProviderResumeState::new(json!({ "session_id": "copilot-session" }));
        assert_eq!(
            known_session_id(Some(state)).expect("the Resume State is readable"),
            Some(CopilotSessionId::new("copilot-session"))
        );
    }

    #[test]
    fn resume_state_shaman_cannot_read_fails_rather_than_opening_a_new_copilot_session() {
        for unusable in [
            json!({}),
            json!({ "session_id": "" }),
            json!("copilot-session"),
        ] {
            let error = known_session_id(Some(ProviderResumeState::new(unusable.clone())))
                .expect_err("unusable Resume State fails the Session startup");
            assert!(
                error
                    .to_string()
                    .contains("Copilot Resume State is invalid"),
                "{unusable} reports what is wrong with it: {error}"
            );
        }
    }
}
