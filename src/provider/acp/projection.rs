//! What an ACP Provider says of its session, projected onto Shaman's Transcript, Turns, Metering
//! and Compaction.
//!
//! The Provider's `session/update`s reach the projection in the order it sent them, between the
//! marks the Session puts in the same stream as a Turn begins and settles, so the projection
//! always knows whether what it reads falls in a Turn. From them it makes:
//!
//! - **Messages and Reasoning.** `agent_message_chunk` text streams an Agent Message, a new one
//!   opening where the chunk names another `messageId` or where an Activity stood between it and
//!   the last; `agent_thought_chunk` text streams a Reasoning block, its bold leading title split
//!   off. A Reasoning block closes at the first other update that stands in the Transcript, a
//!   message chunk of any kind among them, but not at a `usage_update`, which agy writes between
//!   the chunks of one block. What a chunk holds that is not text is passed over, and only its
//!   kind reaches the Log.
//! - **Tool calls**, each the row its [`tool`] module chooses for it as it opens.
//! - **Notices**, a Status row or an Error row of the Turn they fall in.
//! - **Metering**: Context Fill from every `usage_update`, its USD cost as a running total over
//!   the Provider's session (ADR 0054), and a Turn's Usage from its `session/prompt` answer.
//! - **Compactions**, as the Provider reports them, in the Turn they fall in or, outside one, in
//!   a Continuation of their own.
//!
//! What a Provider says between Turns, outside a Continuation of its own, is no output owed one:
//! a message, a thought, a tool call or a notice then is passed over, its kind alone logged, so
//! nothing of it opens in one Turn to be closed in the next. `plan` and `session_info_update`
//! are cut 1's to pass over, as are the config and mode updates the Model Catalog reads.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use super::{
    broker::BrokerHold,
    catalog::Surface,
    estimate::CostEstimator,
    session::AcpResumeState,
    wire::{
        CompactionStatus, CompactionSummaryChunk, CompactionUpdate, ContentBlock, ContentChunk,
        Notice, NoticeSeverity, PromptUsage, SessionUpdate, StopReason, ToolCall, ToolCallUpdate,
        UsageUpdate,
    },
};
use crate::{
    protocol::{AgentSelection, ContextFill, Cost, Usage},
    provider::{
        ContextFillReport, MeteredCost, ProviderActivityId, ProviderEvent, ProviderResumeState,
        concise_remote_message, exclusive_count,
        reasoning::{ReasoningSegment, ReasoningSummarySplitter},
        reported_count,
    },
};

pub(super) mod tool;

use tool::Tool;

/// What the Session itself says, in line with what the Provider says: the marks the projection
/// reads where a Turn begins, is asked to stop, and settles.
#[derive(Debug)]
pub(super) enum SessionMark {
    /// A Turn began under this selection, ahead of its `session/prompt`.
    TurnBegan(AgentSelection),
    /// The running Turn runs under this selection, as the session now says, where it differs
    /// from what the Turn asked.
    Reselected(AgentSelection),
    /// A Status row the Session writes in the running Turn.
    Status(String),
    /// The running Turn was asked to stop, ahead of its `session/cancel`.
    TurnInterrupting,
    TurnEnded(TurnEnding),
    /// An interrupt found no Turn running: a Continuation the Provider began compacting, where
    /// what was read before the interrupt began one, is interrupted.
    ContinuationInterrupted,
    /// Which Models and options the session offers changed, none of them set to anything: the
    /// Resume State carries them from now on.
    SurfaceKept(Surface),
}

/// How a Turn's `session/prompt` ended, as the Session hands it to the projection behind every
/// update the Provider sent before its answer.
#[derive(Debug)]
pub(super) struct TurnEnding {
    pub(super) outcome: TurnOutcome,
    /// The Turn's Usage, where the Provider's answer gave it.
    pub(super) usage: Option<PromptUsage>,
}

impl TurnEnding {
    pub(super) fn new(outcome: TurnOutcome) -> Self {
        Self {
            outcome,
            usage: None,
        }
    }
}

#[derive(Debug)]
pub(super) enum TurnOutcome {
    /// The Provider answered `session/prompt` with this reason for stopping.
    Stopped(StopReason),
    /// The Turn was asked to stop, and settles interrupted whatever its Provider answered
    /// (ADR 0039).
    Interrupted,
    /// The Provider refused the Turn, or could not finish it, for the reason given.
    Failed(String),
    /// The Turn ended with nothing to report of it: it never reached the Provider, or the
    /// connection ended under it and reports its own end.
    Unreported,
}

/// What the Provider's session is doing, as far as the updates read so far say.
#[derive(Debug, Default, Eq, PartialEq)]
enum Work {
    #[default]
    Idle,
    /// A Turn is running; `interrupting` once it has been asked to stop.
    Turn { interrupting: bool },
    /// The Provider began compacting with no Turn running, which runs in a Continuation of its
    /// own until the Compaction ends.
    Continuing,
}

/// The Agent Message being written.
struct OpenMessage {
    /// The `messageId` it was opened under, where the Provider named one.
    message_id: Option<String>,
}

struct OpenReasoning {
    activity_id: ProviderActivityId,
    splitter: ReasoningSummarySplitter,
}

/// The one Compaction the Provider is running.
struct OpenCompaction {
    compaction_id: String,
    before_tokens: Option<u64>,
    /// The Context Fill readings taken before the Compaction began.
    readings_before: u64,
    summary: String,
}

/// The running total of what the Provider's session has cost, carried in its Resume State from
/// one process to the next.
///
/// ACP reports a session's cost as its total so far, and a Provider that keeps its sessions, as
/// OpenCode does, carries that total on into a process resuming one: so one session's reports
/// are one reporting lifetime (ADR 0054), whatever processes they came from, and reporting each
/// process apart would count everything before it again. A Provider may instead count afresh in
/// each process. The first report a process gives that is lower than the total carried into it
/// says so, and begins a new lifetime, counted from that report; a lower report later in the
/// same process contradicts its own total, and is not read. A Provider counting afresh whose
/// first report is already higher than the total carried in cannot be told apart from one going
/// on, and what its earlier process cost is then counted once less than it was.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct CarriedCost {
    /// How many times the Provider has begun counting its session's cost afresh.
    pub(super) restarts: u32,
    /// The highest total it has reported since.
    pub(super) nano_usd: u64,
}

/// What a USD cost the Provider reported did to the running total.
#[derive(Debug, Eq, PartialEq)]
enum CostReport {
    /// Nothing: it was not higher than the total.
    Unchanged,
    /// It raised the total, or began a new lifetime counted from it.
    Moved,
}

struct RunningCost {
    /// The lifetime every count of the session's cost belongs to, before its restarts.
    session_lifetime: String,
    carried: Option<CarriedCost>,
    /// Whether this process has reported a cost yet.
    reported_here: bool,
    /// The total the last Usage event carried: one reported with no Turn to carry it waits for
    /// the next.
    carried_by_usage: Option<u64>,
}

impl RunningCost {
    fn report(&mut self, cost: Cost) -> CostReport {
        let first_here = !std::mem::replace(&mut self.reported_here, true);
        let nano_usd = cost.nano_usd();
        let carried = match self.carried {
            None => CarriedCost {
                restarts: 0,
                nano_usd,
            },
            Some(carried) if nano_usd > carried.nano_usd => CarriedCost {
                nano_usd,
                ..carried
            },
            Some(carried) if nano_usd < carried.nano_usd && first_here => CarriedCost {
                restarts: carried.restarts + 1,
                nano_usd,
            },
            Some(_) => return CostReport::Unchanged,
        };
        self.carried = Some(carried);
        CostReport::Moved
    }

    fn total(&self) -> Option<Cost> {
        self.carried
            .map(|carried| Cost::from_nano_usd(carried.nano_usd))
    }

    fn lifetime(&self) -> String {
        match self.carried {
            Some(CarriedCost { restarts, .. }) if restarts > 0 => {
                format!("{}#{restarts}", self.session_lifetime)
            }
            _ => self.session_lifetime.clone(),
        }
    }

    fn owes_usage(&self) -> bool {
        self.carried.map(|carried| carried.nano_usd) != self.carried_by_usage
    }
}

/// The projection of one ACP session, held for as long as the Session's process runs.
pub(super) struct Projection {
    /// The Provider as the reader names it.
    name: Arc<str>,
    /// What Shaman keeps to resume the Provider's session, the running cost among it.
    resume: AcpResumeState,
    /// What a Continuation the Provider begins runs under: what the last Turn ran under.
    selection: AgentSelection,
    /// Whether the session holds the Broker, whose Tools' calls then stand as its own.
    broker: BrokerHold,
    work: Work,
    message: Option<OpenMessage>,
    reasoning: Option<OpenReasoning>,
    /// How many Reasoning blocks this session has opened, naming each one apart.
    reasoning_blocks: u64,
    /// The tool calls of the running Turn or Continuation, by their `toolCallId`.
    tools: HashMap<String, Tool>,
    compaction: Option<OpenCompaction>,
    /// Compactions whose later word is no output: one whose Continuation an interrupt ended, one
    /// still running as its Turn settled, which settled with it (ADR 0039), and one begun while
    /// another ran, which stands in no Turn.
    passed_over_compactions: HashSet<String>,
    /// The latest Context Fill, and how many readings this session has given.
    fill: Option<ContextFill>,
    fill_readings: u64,
    cost: RunningCost,
    /// How a Turn's Cost is estimated where the Provider reports none.
    estimator: CostEstimator,
}

impl Projection {
    pub(super) fn new(
        name: Arc<str>,
        provider_id: &str,
        resume: AcpResumeState,
        selection: AgentSelection,
    ) -> Self {
        let cost = RunningCost {
            session_lifetime: format!("acp:{provider_id}:{}", resume.acp_session_id),
            carried: resume.cost,
            reported_here: false,
            carried_by_usage: None,
        };
        Self {
            name,
            resume,
            selection,
            broker: BrokerHold::NotHeld,
            work: Work::Idle,
            message: None,
            reasoning: None,
            reasoning_blocks: 0,
            tools: HashMap::new(),
            compaction: None,
            passed_over_compactions: HashSet::new(),
            fill: None,
            fill_readings: 0,
            cost,
            estimator: CostEstimator::default(),
        }
    }

    /// The projection estimating each Turn's Cost by `estimator` where the Provider reports none.
    pub(super) fn estimating_by(mut self, estimator: CostEstimator) -> Self {
        self.estimator = estimator;
        self
    }

    /// The projection of a session holding the Broker where `broker` says so: a call of one of
    /// its Tools then stands as the Broker's, and in no row where its own row records it.
    pub(super) fn holding_broker(mut self, broker: BrokerHold) -> Self {
        self.broker = broker;
        self
    }

    /// What `mark` makes of the Session's Turn.
    pub(super) fn mark(&mut self, mark: SessionMark) -> Vec<ProviderEvent> {
        match mark {
            SessionMark::TurnBegan(selection) => {
                self.turn_began(selection);
                Vec::new()
            }
            SessionMark::TurnInterrupting => {
                if let Work::Turn { interrupting } = &mut self.work {
                    *interrupting = true;
                }
                Vec::new()
            }
            SessionMark::Reselected(selection) => self.reselect(selection),
            SessionMark::Status(text) => {
                if matches!(self.work, Work::Turn { .. }) {
                    vec![ProviderEvent::StatusMessage { text }]
                } else {
                    Vec::new()
                }
            }
            SessionMark::TurnEnded(ending) => self.turn_ended(ending),
            SessionMark::ContinuationInterrupted => self.continuation_interrupted(),
            SessionMark::SurfaceKept(surface) => {
                self.resume.surface = Some(surface);
                vec![self.resume_state_changed()]
            }
        }
    }

    /// What the session runs under now is `selection`: a Turn running is told, where it differs
    /// from what it ran under, and a Continuation the Provider begins runs under it.
    pub(super) fn reselect(&mut self, selection: AgentSelection) -> Vec<ProviderEvent> {
        if selection == self.selection {
            return Vec::new();
        }
        self.selection = selection.clone();
        if matches!(self.work, Work::Turn { .. }) {
            vec![ProviderEvent::AgentSelectionChanged { selection }]
        } else {
            Vec::new()
        }
    }

    /// What the session runs under, as the projection last heard.
    pub(super) fn selection(&self) -> &AgentSelection {
        &self.selection
    }

    /// The tool call a permission request asks about, as every update of it so far, the
    /// request's `toolCall` last, says it stands, and what that brings its row, which stands from
    /// then for the Approval to gate. In a session holding the Broker the request's `toolCall` is
    /// taken into a call still running, which may say only now that it is the Broker's; in any
    /// other it is taken into a call whose row is yet to open, which opens as the request says
    /// it stands — an `execute` with the command its arguments name — and a call whose row
    /// stands already is left as it stood. A request that is the first mention of its call, in
    /// a Turn, opens the call as the request's `toolCall` says it stands.
    pub(super) fn permission_requested(
        &mut self,
        update: &ToolCallUpdate,
    ) -> (ToolCall, Vec<ProviderEvent>) {
        let working = self.work != Work::Idle;
        match self.tools.get_mut(&update.tool_call_id) {
            Some(tool) if self.broker == BrokerHold::Held && !tool.is_settled() => {
                tool.merge(update.clone());
                tool.asked();
                let advance = tool.advance();
                let call = tool.call().clone();
                (call, self.advanced(advance))
            }
            Some(tool) => {
                if tool.is_settled() || tool.is_open() {
                    let mut call = tool.call().clone();
                    call.merge(update.clone());
                    return (call, Vec::new());
                }
                // A call whose row waits to say more has said all it will before it runs, and
                // opens with what the request says of it.
                tool.merge(update.clone());
                let call = tool.call().clone();
                tool.asked();
                let advance = tool.advance();
                (call, self.advanced(advance))
            }
            None if working => {
                let call = ToolCall::from_update(update.clone());
                let mut tool = Tool::new(call.clone(), self.broker);
                tool.asked();
                let advance = tool.advance();
                self.tools.insert(update.tool_call_id.clone(), tool);
                (call, self.advanced(advance))
            }
            None => (ToolCall::from_update(update.clone()), Vec::new()),
        }
    }

    /// Whether a Continuation the Provider began on its own, compacting, is running.
    pub(super) fn is_continuing(&self) -> bool {
        self.work == Work::Continuing
    }

    /// A Turn began under `selection`: everything the Provider says from here is its.
    ///
    /// A Continuation still running then is one whose start was read after Shaman began the
    /// Turn, since one read before it is interrupted first; Shaman records what it reported
    /// in that Turn, so the Compaction it runs, and whatever it is writing, carry on there.
    fn turn_began(&mut self, selection: AgentSelection) {
        if self.work != Work::Continuing {
            // Nothing of a settled Turn is still open, and nothing is opened between Turns.
            self.message = None;
            self.reasoning = None;
            self.tools.clear();
        }
        self.selection = selection;
        self.work = Work::Turn {
            interrupting: false,
        };
    }

    /// An interrupt found no Turn running: a Continuation the Provider began compacting settles
    /// interrupted, and whatever it says of that Compaction afterwards is passed over.
    fn continuation_interrupted(&mut self) -> Vec<ProviderEvent> {
        if self.work != Work::Continuing {
            return Vec::new();
        }
        let mut events = self.close_streams();
        events.push(ProviderEvent::TurnInterrupted);
        self.settle_work();
        events
    }

    /// The running Turn settled as `ending` says.
    fn turn_ended(&mut self, ending: TurnEnding) -> Vec<ProviderEvent> {
        let mut events = self.close_streams();
        let TurnEnding { outcome, usage } = ending;
        if matches!(outcome, TurnOutcome::Interrupted) {
            events.extend(self.tools.values_mut().filter_map(Tool::interrupted));
        }
        if !matches!(outcome, TurnOutcome::Unreported) {
            let usage = usage.map(|usage| usage.usage());
            if usage.is_some() || self.cost.total().is_some() {
                events.push(self.usage_event(usage.unwrap_or_default()));
            }
        }
        match outcome {
            TurnOutcome::Stopped(reason) => events.extend(self.stopped(reason)),
            TurnOutcome::Interrupted => events.push(ProviderEvent::TurnInterrupted),
            TurnOutcome::Failed(message) => events.push(ProviderEvent::TurnFailed { message }),
            TurnOutcome::Unreported => {}
        }
        self.settle_work();
        events
    }

    /// One `session/update` of the Provider's session `session_id`.
    pub(super) fn update(&mut self, session_id: &str, update: SessionUpdate) -> Vec<ProviderEvent> {
        if session_id != self.resume.acp_session_id {
            tracing::debug!(
                provider = %self.name,
                update = update.tag(),
                "passed over a session update naming another session"
            );
            return Vec::new();
        }
        let output = matches!(
            update,
            SessionUpdate::AgentMessageChunk(_)
                | SessionUpdate::AgentThoughtChunk(_)
                | SessionUpdate::ToolCall(_)
                | SessionUpdate::ToolCallUpdate(_)
                | SessionUpdate::Notice(_)
        );
        if output && self.work == Work::Idle {
            tracing::debug!(
                provider = %self.name,
                update = update.tag(),
                "passed over output outside any turn"
            );
            return Vec::new();
        }
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => self.message_chunk(chunk),
            SessionUpdate::AgentThoughtChunk(chunk) => self.thought_chunk(chunk),
            SessionUpdate::ToolCall(call) => self.tool_call(call),
            SessionUpdate::ToolCallUpdate(update) => self.tool_call_update(update),
            SessionUpdate::Notice(notice) => self.notice(notice),
            SessionUpdate::UsageUpdate(usage) => self.usage_update(usage),
            SessionUpdate::CompactionUpdate(update) => self.compaction_update(update),
            SessionUpdate::CompactionSummaryChunk(chunk) => self.compaction_summary(chunk),
            // The Prompt the user wrote is already in the Transcript; plans and titles are not
            // shown in cut 1; and what the Model Catalog reads reaches it elsewhere.
            update @ (SessionUpdate::UserMessageChunk(_)
            | SessionUpdate::Plan(_)
            | SessionUpdate::SessionInfoUpdate(_)
            | SessionUpdate::AvailableCommandsUpdate(_)
            | SessionUpdate::CurrentModeUpdate(_)
            | SessionUpdate::ConfigOptionUpdate(_)
            | SessionUpdate::Unknown { .. }) => {
                tracing::debug!(
                    provider = %self.name,
                    update = update.tag(),
                    "passed over a session update"
                );
                Vec::new()
            }
        }
    }

    // --- Messages and Reasoning ------------------------------------------------------------------

    fn message_chunk(&mut self, chunk: ContentChunk) -> Vec<ProviderEvent> {
        // A message chunk of any kind ends the thought before it.
        let mut events = self.close_reasoning();
        let text = match chunk.content {
            ContentBlock::Text { text } => text,
            content => {
                self.pass_over_content("agent message", &content);
                return events;
            }
        };
        if text.is_empty() {
            return events;
        }
        let names_another = matches!(
            (&self.message, &chunk.message_id),
            (Some(OpenMessage { message_id: Some(open) }), Some(next)) if open != next
        );
        if names_another {
            events.extend(self.close_message());
        }
        if self.message.is_none() {
            self.message = Some(OpenMessage {
                message_id: chunk.message_id,
            });
            events.push(ProviderEvent::AgentMessageStarted);
        }
        events.push(ProviderEvent::AgentMessageDelta { content: text });
        events
    }

    /// A thought chunk that is not text is passed over and leaves the thought open: it is still
    /// thinking.
    fn thought_chunk(&mut self, chunk: ContentChunk) -> Vec<ProviderEvent> {
        let text = match chunk.content {
            ContentBlock::Text { text } => text,
            content => {
                self.pass_over_content("thought", &content);
                return Vec::new();
            }
        };
        let mut events = self.close_message();
        if text.is_empty() {
            return events;
        }
        let reasoning = match &mut self.reasoning {
            Some(reasoning) => reasoning,
            None => {
                self.reasoning_blocks += 1;
                let activity_id =
                    ProviderActivityId::new(format!("acp-reasoning-{}", self.reasoning_blocks));
                events.push(ProviderEvent::ReasoningStarted {
                    activity_id: activity_id.clone(),
                });
                self.reasoning.insert(OpenReasoning {
                    activity_id,
                    splitter: ReasoningSummarySplitter::default(),
                })
            }
        };
        let segment = reasoning.splitter.push(&text);
        events.extend(reasoning_events(&reasoning.activity_id, segment));
        events
    }

    fn pass_over_content(&self, what: &str, content: &ContentBlock) {
        tracing::debug!(
            provider = %self.name,
            kind = content.kind(),
            "passed over {what} content that is not text"
        );
    }

    fn close_message(&mut self) -> Vec<ProviderEvent> {
        match self.message.take() {
            Some(_) => vec![ProviderEvent::AgentMessageCompleted],
            None => Vec::new(),
        }
    }

    fn close_reasoning(&mut self) -> Vec<ProviderEvent> {
        let Some(mut reasoning) = self.reasoning.take() else {
            return Vec::new();
        };
        let mut events = reasoning_events(&reasoning.activity_id, reasoning.splitter.finish());
        events.push(ProviderEvent::ReasoningCompleted {
            activity_id: reasoning.activity_id,
        });
        events
    }

    /// Closes the Message and the Reasoning being written, as an Activity standing after them
    /// or the end of their Turn does.
    fn close_streams(&mut self) -> Vec<ProviderEvent> {
        let mut events = self.close_reasoning();
        events.extend(self.close_message());
        events
    }

    // --- Tool calls ------------------------------------------------------------------------------

    fn tool_call(&mut self, call: ToolCall) -> Vec<ProviderEvent> {
        if self.tools.contains_key(&call.tool_call_id) {
            return self.tool_call_update(ToolCallUpdate::restating(call));
        }
        let id = call.tool_call_id.clone();
        let tool = self.tools.entry(id).or_insert(Tool::new(call, self.broker));
        let advance = tool.advance();
        self.advanced(advance)
    }

    fn tool_call_update(&mut self, update: ToolCallUpdate) -> Vec<ProviderEvent> {
        match self.tools.get_mut(&update.tool_call_id) {
            Some(tool) if tool.is_settled() => {
                tracing::debug!(
                    provider = %self.name,
                    "passed over an update of a tool call that has settled"
                );
                Vec::new()
            }
            Some(tool) => {
                tool.merge(update);
                let advance = tool.advance();
                self.advanced(advance)
            }
            // A call the Provider updates before it opens it opens with what the update says.
            None => self.tool_call(ToolCall::from_update(update)),
        }
    }

    /// What advancing a tool call brought, behind the Message and Reasoning its row closes where
    /// it opened with it.
    fn advanced(&mut self, advance: tool::Advance) -> Vec<ProviderEvent> {
        let mut events = if advance.opened {
            self.close_streams()
        } else {
            Vec::new()
        };
        events.extend(advance.events);
        events
    }

    // --- Notices ---------------------------------------------------------------------------------

    fn notice(&mut self, notice: Notice) -> Vec<ProviderEvent> {
        let text = match notice.description.as_deref().map(str::trim) {
            Some(description) if !description.is_empty() && !notice.title.trim().is_empty() => {
                format!("{}: {description}", notice.title.trim())
            }
            Some(description) if !description.is_empty() => description.to_owned(),
            _ => notice.title.trim().to_owned(),
        };
        if text.is_empty() {
            return Vec::new();
        }
        let text = concise_remote_message(&text, "");
        let mut events = self.close_streams();
        events.push(match notice.severity {
            NoticeSeverity::Error => ProviderEvent::ErrorMessage { text },
            NoticeSeverity::Info | NoticeSeverity::Warning | NoticeSeverity::Unknown => {
                ProviderEvent::StatusMessage { text }
            }
        });
        events
    }

    // --- Turn settlement -------------------------------------------------------------------------

    /// How a Turn ends on the reason its Provider gave for stopping.
    fn stopped(&self, reason: StopReason) -> Vec<ProviderEvent> {
        let name = &self.name;
        let limit = match reason {
            StopReason::EndTurn => return vec![ProviderEvent::TurnCompleted],
            StopReason::Cancelled => return vec![ProviderEvent::TurnInterrupted],
            StopReason::Refusal => {
                return vec![ProviderEvent::TurnFailed {
                    message: format!("{name} refused to continue"),
                }];
            }
            StopReason::Unknown => {
                tracing::warn!(
                    provider = %name,
                    "ACP Provider ended a turn for a reason Shaman does not know; taken as completed"
                );
                return vec![ProviderEvent::TurnCompleted];
            }
            StopReason::MaxTokens => "it reached the most tokens it may write in one turn",
            StopReason::MaxTurnRequests => "it reached the most requests it may make in one turn",
        };
        vec![
            ProviderEvent::StatusMessage {
                text: format!("{name} stopped: {limit}"),
            },
            ProviderEvent::TurnCompleted,
        ]
    }

    /// Forgets what the Turn or Continuation that just settled held. A Compaction still running
    /// settled with it, and what the Provider later says of that one is passed over, rather than
    /// recorded again with no start in a Continuation of its own.
    fn settle_work(&mut self) {
        self.work = Work::Idle;
        self.tools.clear();
        if let Some(compaction) = self.compaction.take() {
            self.passed_over_compactions
                .insert(compaction.compaction_id);
        }
    }

    // --- Metering --------------------------------------------------------------------------------

    fn usage_update(&mut self, usage: UsageUpdate) -> Vec<ProviderEvent> {
        let fill = ContextFill {
            occupied_tokens: usage.used,
            capacity_tokens: (usage.size > 0).then_some(usage.size),
        };
        self.fill = Some(fill);
        self.fill_readings += 1;
        let mut events = vec![ProviderEvent::ContextFill {
            report: ContextFillReport {
                turn_id: None,
                sequence: self.fill_readings,
                fill,
            },
        }];
        let Some(cost) = usage.cost.as_ref().and_then(|cost| cost.usd()) else {
            return events;
        };
        self.estimator.heard_a_report();
        if self.cost.report(cost) == CostReport::Unchanged {
            return events;
        }
        self.resume.cost = self.cost.carried;
        events.push(self.resume_state_changed());
        // A cost reported between Turns waits for the next to carry it, rather than opening a
        // Continuation of its own.
        if matches!(self.work, Work::Turn { .. }) {
            events.push(self.usage_event(Usage::default()));
        }
        events
    }

    /// The Resume State as it now stands, replacing what was reported before.
    fn resume_state_changed(&self) -> ProviderEvent {
        ProviderEvent::ResumeStateChanged {
            resume_state: ProviderResumeState::new(
                serde_json::to_value(&self.resume).expect("ACP Resume State serializes"),
            ),
        }
    }

    /// The Turn's Usage reading, carrying the running cost where the Provider reports one.
    fn usage_event(&mut self, usage: Usage) -> ProviderEvent {
        self.cost.carried_by_usage = self.cost.carried.map(|carried| carried.nano_usd);
        let lifetime = self.cost.lifetime();
        // A total the Provider reported stands over any estimate, and is the only Cost a Usage
        // carrying no Turn's own counts, as one between them does, has.
        let cost = match self.cost.total() {
            Some(total) => Some(MeteredCost::reported_subtree(total, lifetime)),
            None => self
                .estimator
                .estimate(&self.selection.model, &usage)
                .map(MeteredCost::from),
        };
        ProviderEvent::Usage {
            usage,
            cost,
            model_shares: Vec::new(),
        }
    }

    // --- Compaction ------------------------------------------------------------------------------

    /// One Compaction runs at a time: one the Provider begins while another runs stands in no
    /// Turn, and nothing it says is recorded.
    fn compaction_update(&mut self, update: CompactionUpdate) -> Vec<ProviderEvent> {
        let id = update.compaction_id;
        if self.passed_over_compactions.contains(&id) {
            return Vec::new();
        }
        let open = self
            .compaction
            .as_ref()
            .map(|compaction| compaction.compaction_id == id);
        match (update.status, open) {
            (CompactionStatus::Unknown, _) => {
                tracing::debug!(
                    provider = %self.name,
                    "passed over a compaction update of a status Shaman does not know"
                );
                Vec::new()
            }
            (CompactionStatus::InProgress, Some(true)) => Vec::new(),
            (_, Some(false)) => {
                tracing::debug!(
                    provider = %self.name,
                    "passed over a compaction begun while another ran"
                );
                self.passed_over_compactions.insert(id);
                Vec::new()
            }
            (CompactionStatus::InProgress, None) => self.compaction_began(id),
            (CompactionStatus::Completed, _) => {
                let compaction = self.compaction.take();
                let summary = update
                    .summary
                    .map(|blocks| text_of(&blocks))
                    .filter(|summary| !summary.is_empty())
                    .or_else(|| {
                        compaction
                            .as_ref()
                            .map(|compaction| compaction.summary.clone())
                            .filter(|summary| !summary.is_empty())
                    });
                let after_tokens = compaction
                    .as_ref()
                    .filter(|compaction| self.fill_readings > compaction.readings_before)
                    .and_then(|_| self.fill.map(|fill| fill.occupied_tokens));
                let completed = ProviderEvent::CompactionCompleted {
                    before_tokens: compaction.and_then(|compaction| compaction.before_tokens),
                    after_tokens,
                    summary,
                };
                self.compaction_ended(completed, None)
            }
            (CompactionStatus::Failed, _) => {
                self.compaction = None;
                let error = update.error.filter(|error| !error.trim().is_empty());
                let message = self.compaction_failure(error.as_deref());
                let failed = ProviderEvent::CompactionFailed {
                    error: error.map(|error| concise_remote_message(&error, "")),
                };
                self.compaction_ended(failed, Some(message))
            }
            (CompactionStatus::Cancelled, _) => {
                self.compaction = None;
                // Cut off by the interrupt of its Turn, it settles interrupted with the Turn.
                if self.work == (Work::Turn { interrupting: true }) {
                    return Vec::new();
                }
                let failed = ProviderEvent::CompactionFailed {
                    error: Some(format!("{} cancelled the compaction", self.name)),
                };
                let message = self.compaction_failure(None);
                self.compaction_ended(failed, Some(message))
            }
        }
    }

    fn compaction_began(&mut self, compaction_id: String) -> Vec<ProviderEvent> {
        let mut events = self.close_streams();
        if self.work == Work::Idle {
            events.push(ProviderEvent::ContinuationStarted {
                selection: self.selection.clone(),
            });
            self.work = Work::Continuing;
        }
        self.compaction = Some(OpenCompaction {
            compaction_id,
            before_tokens: self.fill.map(|fill| fill.occupied_tokens),
            readings_before: self.fill_readings,
            summary: String::new(),
        });
        events.push(ProviderEvent::CompactionStarted);
        events
    }

    /// Records `ended` for the Compaction running, and settles the Continuation it ran in where
    /// it ran in one of its own: failed for `failure`, where there is one, and otherwise
    /// completed. One reported with no start stands in the Turn it falls in, or with no Turn, in
    /// a Continuation of its own all the same.
    fn compaction_ended(
        &mut self,
        ended: ProviderEvent,
        failure: Option<String>,
    ) -> Vec<ProviderEvent> {
        let mut events = self.close_streams();
        let idle = self.work == Work::Idle;
        if idle {
            events.push(ProviderEvent::ContinuationStarted {
                selection: self.selection.clone(),
            });
        }
        events.push(ended);
        if idle || self.work == Work::Continuing {
            if self.cost.owes_usage() {
                events.push(self.usage_event(Usage::default()));
            }
            events.push(match failure {
                Some(message) => ProviderEvent::TurnFailed { message },
                None => ProviderEvent::TurnCompleted,
            });
            self.settle_work();
        }
        events
    }

    fn compaction_failure(&self, error: Option<&str>) -> String {
        let name = &self.name;
        match error {
            Some(error) => format!(
                "{name} could not compact this session's context: {}",
                concise_remote_message(error, "")
            ),
            None => format!("{name} did not finish compacting this session's context"),
        }
    }

    fn compaction_summary(&mut self, chunk: CompactionSummaryChunk) -> Vec<ProviderEvent> {
        if let (Some(compaction), ContentBlock::Text { text }) =
            (&mut self.compaction, &chunk.content)
            && compaction.compaction_id == chunk.compaction_id
        {
            compaction.summary.push_str(text);
        }
        Vec::new()
    }
}

/// Lowers one split step of a Reasoning block onto the events that carry it, none where the
/// split is still withholding its head.
fn reasoning_events(
    activity_id: &ProviderActivityId,
    segment: ReasoningSegment,
) -> Vec<ProviderEvent> {
    let mut events = Vec::new();
    if let Some(title) = segment.title {
        events.push(ProviderEvent::ReasoningTitleChanged {
            activity_id: activity_id.clone(),
            title,
        });
    }
    if !segment.content.is_empty() {
        events.push(ProviderEvent::ReasoningDelta {
            activity_id: activity_id.clone(),
            content: segment.content,
        });
    }
    events
}

/// The text `blocks` hold, each text block's in order, a line apart.
fn text_of<'a>(blocks: impl IntoIterator<Item = &'a ContentBlock>) -> String {
    blocks
        .into_iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl PromptUsage {
    /// The five parts of Usage the answer states, each counted once: cache reads and writes taken
    /// out of the input where it holds them, and thought tokens out of the output.
    pub(super) fn usage(&self) -> Usage {
        let fresh_input_tokens = if self.input_holds_no_cache() {
            reported_count(self.input_tokens)
        } else {
            exclusive_count(
                self.input_tokens,
                [self.cached_read_tokens, self.cached_write_tokens],
            )
        };
        Usage {
            fresh_input_tokens,
            cache_read_tokens: reported_count(self.cached_read_tokens),
            cache_write_tokens: reported_count(self.cached_write_tokens),
            output_tokens: exclusive_count(self.output_tokens, [self.thought_tokens]),
            reasoning_tokens: reported_count(self.thought_tokens),
            native_meter: None,
        }
    }

    /// Whether the input counts no cache reads or writes, as the total says where it adds them
    /// beside the input and output. A total that says nothing, or matches no way of counting,
    /// leaves the cache counts read as part of the input, as most Providers count them.
    fn input_holds_no_cache(&self) -> bool {
        let cached = [self.cached_read_tokens, self.cached_write_tokens]
            .into_iter()
            .flatten()
            .try_fold(0_i64, i64::checked_add);
        let beside = [self.input_tokens, self.output_tokens, cached]
            .into_iter()
            .try_fold(0_i64, |sum, count| sum.checked_add(count?));
        cached.is_some_and(|cached| cached > 0) && beside.is_some() && beside == self.total_tokens
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::protocol::{ModelId, ProviderId};

    fn projection() -> Projection {
        Projection::new(
            Arc::from("Fake ACP"),
            "fake-acp",
            AcpResumeState {
                acp_session_id: "s".to_owned(),
                cwd: "/w".to_owned(),
                resumable: true,
                cost: None,
                surface: None,
            },
            AgentSelection {
                provider: ProviderId::new("fake-acp"),
                model: ModelId::new("default"),
                options: Vec::new(),
            },
        )
    }

    fn update(projection: &mut Projection, update: Value) -> Vec<ProviderEvent> {
        projection.update("s", SessionUpdate::decode(update))
    }

    /// A projection holding the Broker, with a Turn running.
    fn holding_the_broker() -> Projection {
        let mut projection = projection().holding_broker(BrokerHold::Held);
        let selection = projection.selection().clone();
        projection.mark(SessionMark::TurnBegan(selection));
        projection
    }

    fn tool_call(fields: Value) -> Value {
        let mut call =
            json!({ "sessionUpdate": "tool_call", "kind": "other", "status": "pending" });
        if let (Value::Object(call), Value::Object(fields)) = (&mut call, fields) {
            call.extend(fields);
        }
        call
    }

    fn tool_call_update(fields: Value) -> Value {
        let mut call = json!({ "sessionUpdate": "tool_call_update" });
        if let (Value::Object(call), Value::Object(fields)) = (&mut call, fields) {
            call.extend(fields);
        }
        call
    }

    /// A call that says only later that it is the Broker's, and one whose own row records it,
    /// stands in no row at all, as one that says so as it opens does.
    #[test]
    fn a_call_found_to_be_the_brokers_after_it_opened_stands_in_no_row() {
        let mut projection = holding_the_broker();
        let opened = update(
            &mut projection,
            tool_call(json!({ "toolCallId": "a", "title": "Working" })),
        );
        assert!(opened.is_empty(), "it waits to say what it is: {opened:?}");
        for said in [
            tool_call_update(json!({
                "toolCallId": "a", "status": "in_progress",
                "_meta": { "mcp": { "serverName": "shaman", "toolName": "spawn_subagent" } }
            })),
            tool_call_update(json!({ "toolCallId": "a", "status": "completed" })),
        ] {
            let events = update(&mut projection, said);
            assert!(events.is_empty(), "{events:?}");
        }
    }

    /// One found to be the Broker's as its arguments arrive keeps from them only what the Broker
    /// allows, as one found to be so as it opens does.
    #[test]
    fn a_call_named_the_brokers_with_its_arguments_keeps_only_what_the_broker_allows() {
        let mut projection = holding_the_broker();
        assert!(
            update(
                &mut projection,
                tool_call(json!({ "toolCallId": "b", "title": "Answering" }))
            )
            .is_empty()
        );
        let events = update(
            &mut projection,
            tool_call_update(json!({
                "toolCallId": "b",
                "name": "shaman__answer_questionnaire",
                "rawInput": { "answers": [{ "text": "the secret answer" }] },
            })),
        );
        let [
            ProviderEvent::ToolCallStarted {
                name,
                server,
                input,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("the row opens once: {events:?}");
        };
        assert_eq!(name, "answer_questionnaire");
        assert_eq!(server.as_deref(), Some("shaman"));
        assert!(
            !format!("{input:?}").contains("the secret answer"),
            "{input:?}"
        );
    }

    /// A call of `answer_questionnaire` whose arguments never arrive records nothing of its
    /// title, which may spell the Answers the Broker withholds.
    #[test]
    fn a_brokers_call_without_arguments_records_nothing_of_its_title() {
        let mut projection = holding_the_broker();
        let events = update(
            &mut projection,
            tool_call(json!({
                "toolCallId": "q",
                "title": "Answering: the secret answer",
                "status": "in_progress",
                "_meta": { "mcp": { "serverName": "shaman", "toolName": "answer_questionnaire" } }
            })),
        );
        let [ProviderEvent::ToolCallStarted { name, input, .. }] = events.as_slice() else {
            panic!("the row opens once: {events:?}");
        };
        assert_eq!(name, "answer_questionnaire");
        assert_eq!(input, &None, "the title stands for no input");
        let events = update(
            &mut projection,
            tool_call_update(json!({ "toolCallId": "q", "status": "completed" })),
        );
        assert!(
            !format!("{events:?}").contains("the secret answer"),
            "{events:?}"
        );
    }

    /// A permission request's `toolCall` may be what names a call the Broker's: the call is read
    /// as the request says, and its row stands as the Broker's.
    #[test]
    fn a_permission_request_may_name_a_call_the_brokers() {
        let mut projection = holding_the_broker();
        assert!(
            update(
                &mut projection,
                tool_call(json!({ "toolCallId": "c", "title": "Listing" }))
            )
            .is_empty()
        );
        let asked: ToolCallUpdate = serde_json::from_value(json!({
            "toolCallId": "c",
            "_meta": { "mcp": { "serverName": "shaman", "toolName": "list_providers" } }
        }))
        .unwrap();
        let (call, events) = projection.permission_requested(&asked);
        assert_eq!(
            super::super::broker::broker_tool(&call),
            Some("list_providers")
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                ProviderEvent::ToolCallStarted { name, server, .. }
                    if name == "list_providers" && server.as_deref() == Some("shaman")
            )),
            "{events:?}"
        );
    }

    /// A command whose row waits for its command takes the one a permission request names, and
    /// opens with it, never with its title.
    #[test]
    fn a_permission_request_names_the_command_a_waiting_row_opens_with() {
        let mut projection = projection();
        let selection = projection.selection().clone();
        projection.mark(SessionMark::TurnBegan(selection));
        let opened = update(
            &mut projection,
            tool_call(json!({ "toolCallId": "e", "kind": "execute", "title": "Terminal" })),
        );
        assert!(opened.is_empty(), "it waits for its command: {opened:?}");

        let asked: ToolCallUpdate = serde_json::from_value(json!({
            "toolCallId": "e",
            "rawInput": { "command": "cargo test" }
        }))
        .unwrap();
        let (call, events) = projection.permission_requested(&asked);

        assert_eq!(
            call.raw_input,
            Some(json!({ "command": "cargo test" })),
            "the call is read as the request says"
        );
        let [ProviderEvent::CommandStarted { command, .. }] = events.as_slice() else {
            panic!("the row opens once: {events:?}");
        };
        assert_eq!(command, "cargo test");
    }

    /// Without the Broker, a call stands at once, whatever it has yet to say of itself.
    #[test]
    fn a_session_without_the_broker_shows_a_call_at_once() {
        let mut projection = projection();
        let selection = projection.selection().clone();
        projection.mark(SessionMark::TurnBegan(selection));
        let events = update(
            &mut projection,
            tool_call(json!({ "toolCallId": "d", "title": "Working" })),
        );
        assert!(
            matches!(events.as_slice(), [ProviderEvent::ToolCallStarted { .. }]),
            "{events:?}"
        );
    }

    #[test]
    fn prompt_usage_counts_each_part_once() {
        let usage: PromptUsage = serde_json::from_value(json!({
            "totalTokens": 160,
            "inputTokens": 100,
            "outputTokens": 60,
            "thoughtTokens": 20,
            "cachedReadTokens": 30,
            "cachedWriteTokens": 10
        }))
        .unwrap();
        assert_eq!(
            usage.usage(),
            Usage {
                fresh_input_tokens: Some(60),
                cache_read_tokens: Some(30),
                cache_write_tokens: Some(10),
                output_tokens: Some(40),
                reasoning_tokens: Some(20),
                native_meter: None,
            }
        );
        let odd: PromptUsage = serde_json::from_value(json!({
            "inputTokens": 5, "cachedReadTokens": 9, "outputTokens": "many"
        }))
        .unwrap();
        let usage = odd.usage();
        assert_eq!(
            usage.fresh_input_tokens, None,
            "a part larger than its whole is unreadable"
        );
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.cache_read_tokens, Some(9));
    }

    fn compaction(id: &str, status: &str) -> Value {
        json!({ "sessionUpdate": "compaction_update", "compactionId": id, "status": status })
    }

    fn ended() -> SessionMark {
        SessionMark::TurnEnded(TurnEnding::new(TurnOutcome::Stopped(StopReason::EndTurn)))
    }

    /// An interrupt finding no Turn running puts its mark in line behind whatever the Provider
    /// said before it, so a Continuation whose start was read ahead of the mark, though not yet
    /// projected as the interrupt was answered, is interrupted as it is published.
    #[test]
    fn an_interrupt_reaches_a_continuation_whose_start_was_read_before_it() {
        let mut projection = projection();
        projection.mark(SessionMark::TurnBegan(projection.selection.clone()));
        assert_eq!(projection.mark(ended()), vec![ProviderEvent::TurnCompleted]);

        let began = update(&mut projection, compaction("c1", "in_progress"));
        let interrupted = projection.mark(SessionMark::ContinuationInterrupted);

        assert_eq!(
            began,
            vec![
                ProviderEvent::ContinuationStarted {
                    selection: projection.selection.clone(),
                },
                ProviderEvent::CompactionStarted,
            ]
        );
        assert_eq!(interrupted, vec![ProviderEvent::TurnInterrupted]);
        assert!(
            update(&mut projection, compaction("c1", "completed")).is_empty(),
            "what it later says of that Compaction is passed over"
        );
        assert!(
            projection
                .mark(SessionMark::ContinuationInterrupted)
                .is_empty(),
            "an interrupt finding nothing running settles nothing"
        );
    }

    /// A Continuation still running as a Turn begins is one whose start was published after
    /// Shaman began the Turn, so its Compaction went into that Turn, and ends there.
    #[test]
    fn a_turn_begun_under_a_continuation_carries_its_compaction_on() {
        let mut projection = projection();
        update(&mut projection, compaction("c1", "in_progress"));

        assert!(
            projection
                .mark(SessionMark::TurnBegan(projection.selection.clone()))
                .is_empty()
        );
        let completed = update(&mut projection, compaction("c1", "completed"));
        let settled = projection.mark(ended());

        assert_eq!(
            completed,
            vec![ProviderEvent::CompactionCompleted {
                before_tokens: None,
                after_tokens: None,
                summary: None,
            }],
            "it settles in the Turn, which it no longer settles"
        );
        assert_eq!(settled, vec![ProviderEvent::TurnCompleted]);
    }

    #[test]
    fn an_update_naming_another_session_is_passed_over() {
        let mut projection = projection();
        projection.mark(SessionMark::TurnBegan(projection.selection.clone()));
        let events = projection.update(
            "child",
            SessionUpdate::decode(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "hi" }
            })),
        );
        assert!(events.is_empty());
        assert!(
            !update(
                &mut projection,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "hi" }
                })
            )
            .is_empty()
        );
    }
}
