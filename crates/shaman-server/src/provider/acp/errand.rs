//! One Errand on an ACP Provider, run in a process and a session Shaman starts for it alone and
//! discards (ADR 0011).
//!
//! ACP has no one-shot mode and no way to be handed a schema, so an Errand takes ADR 0011's escape
//! hatch: a fresh process of the Provider, launched in the Errand's directory, opens a session
//! with no MCP servers and so no Broker, takes the Errand's Selection, which names no option only
//! the user chooses, its mode among them, and is sent one Prompt with the shape written into it. The answer is read from the
//! last agent message the Provider sends, from its outermost braces. Everything the Provider asks
//! permission for meanwhile is declined, as `dontAsk` declines it, whatever posture the Provider
//! runs under for the user's own Sessions.
//!
//! What it consumed is read opportunistically: the Usage the `session/prompt` answer gives, which
//! ACP leaves unstable, and the cost the Provider last reported of the session in US dollars,
//! which, the session being the Errand's own, is the Errand's. Where the Provider reports none,
//! the Cost is estimated from the Usage at the rates of the Errand's Model's maker, read only
//! from rates already in hand, as a Turn reads them.
//!
//! An Errand that ends of itself has its session deleted where the Provider offers that, else
//! closed, before its process is asked to stop. One let go of before then — at its deadline, by a
//! Server stopping, or by a caller that stopped waiting — has its process ended at once, with
//! everything it started.

use std::sync::Arc;

use tokio::sync::{broadcast, mpsc};

use super::{
    AcpProvider, AcpTimings,
    catalog::Surface,
    estimate::CostEstimator,
    memory::SessionMemory,
    permission::Reply,
    selection::{Belonging, SelectionApplier},
    session::{Agreed, discard, handshake_unattended, open},
    transport::{AcpIncoming, AcpLaunch, AcpTransport, RequestKind, RpcFailure},
    wire::{ContentBlock, OutgoingContent, PromptParams, PromptResponse, SessionUpdate},
};
use crate::{
    protocol::{Cost, ModelId, Usage},
    provider::{
        ErrandAnswer, ErrandConsumption, ErrandCost, ErrandFailed, ProviderErrand, ProviderError,
        ProviderModelDiscovery, errand_reply_json,
        harness::{ProcessGuard, ProcessRegistry},
    },
};

/// What running an Errand takes from its runtime.
pub(super) struct ErrandStart<'a> {
    pub(super) provider: &'a AcpProvider,
    pub(super) processes: ProcessRegistry,
    pub(super) timings: AcpTimings,
    pub(super) learned: broadcast::Sender<ProviderModelDiscovery>,
    /// How a Cost the Provider does not report is estimated.
    pub(super) estimator: &'a CostEstimator,
}

/// Runs `errand` on a process of its own and answers the JSON the Provider replied, unchecked
/// against the schema, which whoever asked validates (ADR 0011).
pub(super) async fn run(
    start: ErrandStart<'_>,
    errand: ProviderErrand,
) -> Result<ErrandAnswer, ErrandFailed> {
    let ErrandStart {
        provider,
        processes,
        timings,
        learned,
        estimator,
    } = start;
    let name = provider.display_name.as_str();
    let cwd = errand
        .execution_directory
        .to_str()
        .ok_or_else(|| {
            ProviderError::new(format!(
                "the directory of an errand cannot be named to {name}"
            ))
        })?
        .to_owned();
    let AcpLaunch {
        transport,
        mut incoming,
        process,
    } = AcpTransport::launch(
        &provider.harness(Some(errand.execution_directory.clone())),
        processes,
    )
    .await?;
    let ending = EndedUnlessFinished::new(process);
    let Agreed {
        capabilities,
        sign_in,
    } = handshake_unattended(&transport, provider, timings).await?;
    let setup = open(&transport, &sign_in, &cwd, &[], None, timings).await?;
    let acp_session_id = setup.session_id.clone().unwrap_or_default();
    let applier = SelectionApplier::new(
        Belonging {
            provider: provider.id.clone(),
            name: Arc::from(name),
            acp_session_id: acp_session_id.clone(),
            session_id: None,
            memory: SessionMemory::default(),
            learned,
            // An Errand's session is discarded as it ends, and keeps no Resume State.
            resume: None,
        },
        Surface::from_setup(&setup),
    );
    {
        let applier = applier.clone();
        transport.observe_selection(Box::new(move |notification| applier.observe(notification)));
    }
    // Whoever asked has already left out any option only the user chooses, the mode among them
    // (`ModelCatalogService::resolved_errand_selection`).
    applier
        .apply(&transport, &errand.selection, timings.control)
        .await;

    let mut heard = Heard::new(&acp_session_id);
    let answered = ask(
        &transport,
        &mut incoming,
        &mut heard,
        &acp_session_id,
        &errand,
    )
    .await;
    discard(&transport, &capabilities, &acp_session_id, timings.close).await;
    ending.finish();
    transport.close().await;

    let (response, consumption) = match answered {
        Ok(response) => {
            let usage = response.usage.map(|usage| usage.usage());
            let consumption = heard.consumption(usage, estimator, &errand.selection.model);
            (Ok(response), consumption)
        }
        Err(error) => (
            Err(error),
            heard.consumption(None, estimator, &errand.selection.model),
        ),
    };
    let reply = response.and_then(|_| {
        errand_reply_json(heard.reply()).ok_or_else(|| {
            ProviderError::new(format!("{name} answered the errand with no JSON object"))
        })
    });
    match reply {
        Ok(reply) => Ok(ErrandAnswer { reply, consumption }),
        Err(error) => Err(ErrandFailed::measured(error, consumption)),
    }
}

/// Sends the Errand's one Prompt and follows it to its answer, hearing everything the Provider
/// says of the session meanwhile and declining everything it asks permission for.
async fn ask(
    transport: &AcpTransport,
    incoming: &mut mpsc::UnboundedReceiver<AcpIncoming>,
    heard: &mut Heard,
    acp_session_id: &str,
    errand: &ProviderErrand,
) -> Result<PromptResponse, ProviderError> {
    let reply = transport
        .send_request(
            "session/prompt",
            &PromptParams {
                session_id: acp_session_id,
                prompt: vec![OutgoingContent::Text {
                    text: errand.prompt_with_schema(),
                }],
            },
            RequestKind::Turn,
        )
        .await
        .map_err(RpcFailure::into_error)?;
    let answer = reply.wait_in_line();
    tokio::pin!(answer);
    let (answer, _in_line) = loop {
        tokio::select! {
            biased;
            answer = &mut answer => break answer,
            message = incoming.recv() => match message {
                Some(message) => heard.take(transport, message).await?,
                // The answer reports the connection's end.
                None => break answer.await,
            },
        }
    };
    // Everything the Provider said ahead of its answer is in line before it.
    while let Ok(message) = incoming.try_recv() {
        heard.take(transport, message).await?;
    }
    let answer = answer.map_err(RpcFailure::into_error)?;
    Ok(serde_json::from_value(answer).unwrap_or_default())
}

/// What the Provider said of the Errand's session: the text of its latest agent message, and the
/// cost it last reported of the session.
struct Heard {
    acp_session_id: String,
    message: String,
    message_id: Option<String>,
    /// Whether the latest the Provider said was part of the message being read, so a chunk naming
    /// no message carries it on.
    message_open: bool,
    cost: Option<Cost>,
}

impl Heard {
    fn new(acp_session_id: &str) -> Self {
        Self {
            acp_session_id: acp_session_id.to_owned(),
            message: String::new(),
            message_id: None,
            message_open: false,
            cost: None,
        }
    }

    /// Takes in one thing the Provider said, declining a permission it asks for as `dontAsk`
    /// does. A connection that ended fails the Errand.
    async fn take(
        &mut self,
        transport: &AcpTransport,
        message: AcpIncoming,
    ) -> Result<(), ProviderError> {
        match message {
            AcpIncoming::Update(notification) if notification.session_id == self.acp_session_id => {
                match notification.update {
                    SessionUpdate::AgentMessageChunk(chunk) => {
                        // A new message replaces what came before it, so the answer is read from
                        // the last: one the Provider names anew, or, where it names none, one
                        // following a tool call or a thought.
                        let anew = match &chunk.message_id {
                            Some(id) => self.message_id.as_ref() != Some(id),
                            None => !self.message_open,
                        };
                        if anew {
                            self.message.clear();
                            self.message_id = chunk.message_id;
                        }
                        self.message_open = true;
                        if let ContentBlock::Text { text } = chunk.content {
                            self.message.push_str(&text);
                        }
                    }
                    SessionUpdate::ToolCall(_)
                    | SessionUpdate::ToolCallUpdate(_)
                    | SessionUpdate::AgentThoughtChunk(_)
                    | SessionUpdate::UserMessageChunk(_) => self.message_open = false,
                    SessionUpdate::UsageUpdate(usage) => {
                        if let Some(cost) = usage.cost.as_ref().and_then(|cost| cost.usd()) {
                            self.cost = Some(cost);
                        }
                    }
                    _ => {}
                }
            }
            AcpIncoming::PermissionRequested { request_id, params } => {
                // A connection gone reports its own end.
                let _ = transport
                    .answer_permission(&request_id, Reply::Reject.outcome(&params.options))
                    .await;
            }
            AcpIncoming::Lost(error) => return Err(error),
            AcpIncoming::Update(_)
            | AcpIncoming::ElicitationRequested { .. }
            | AcpIncoming::ElicitationCancelled { .. }
            | AcpIncoming::Session(_)
            | AcpIncoming::Closed => {}
        }
        Ok(())
    }

    fn reply(&self) -> &str {
        &self.message
    }

    /// What the Errand consumed: the Usage its answer gave, where it gave one, and the cost the
    /// Provider last reported in US dollars, else one `estimator` makes of that Usage at `model`.
    fn consumption(
        &self,
        usage: Option<Usage>,
        estimator: &CostEstimator,
        model: &ModelId,
    ) -> ErrandConsumption {
        let cost = match self.cost {
            Some(cost) => {
                estimator.heard_a_report();
                Some(ErrandCost::reported(cost))
            }
            None => usage
                .as_ref()
                .and_then(|usage| estimator.estimate(model, usage))
                .map(ErrandCost::from),
        };
        ErrandConsumption { usage, cost }
    }
}

/// The Errand's process, ended at once with everything it started unless the Errand finished:
/// one let go of at its deadline, or by a caller that stopped waiting, leaves nothing running.
struct EndedUnlessFinished {
    process: Option<Arc<ProcessGuard>>,
}

impl EndedUnlessFinished {
    fn new(process: Arc<ProcessGuard>) -> Self {
        Self {
            process: Some(process),
        }
    }

    /// The Errand finished: its process is asked to stop as any is, its exit grace and all.
    fn finish(mut self) {
        if let Some(process) = self.process.take() {
            process.begin_shutdown();
        }
    }
}

impl Drop for EndedUnlessFinished {
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            process.terminate();
        }
    }
}
