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
//!   off, which closes at the first other update that stands in the Transcript. What a chunk holds
//!   that is not text is passed over, and only its kind reaches the Log.
//! - **Tool calls**, whose row is chosen as the call opens and kept whatever a later update says
//!   of its kind, so an Approval asked for it finds the row it gates: an `execute` call is a
//!   Command, an `edit`, `delete` or `move` a File Change, and every other a Tool Call. Their
//!   output streams as what each replacement of `content` appends to the text before it.
//! - **Notices**, a Status row or an Error row of the Turn they fall in, and none outside one.
//! - **Metering**: Context Fill from every `usage_update`, its USD cost as a running total over
//!   the Provider's session (ADR 0054), and a Turn's Usage from its `session/prompt` answer.
//! - **Compactions**, as the Provider reports them, in the Turn they fall in or, outside one, in
//!   a Continuation of their own.
//!
//! `plan` and `session_info_update` are cut 1's to pass over, as are the config and mode updates
//! the Model Catalog reads.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use serde_json::Value;

use super::wire::{
    CompactionStatus, CompactionSummaryChunk, CompactionUpdate, ContentBlock, ContentChunk, Notice,
    NoticeSeverity, PromptUsage, SessionUpdate, StopReason, ToolCall, ToolCallContent,
    ToolCallStatus, ToolCallUpdate, ToolKind, UsageUpdate,
};
use crate::{
    protocol::{AgentSelection, ContextFill, Cost, FileChange, FileRead, ReadLayout, Usage},
    provider::{
        ContextFillReport, MeteredCost, ProviderActivityId, ProviderCommandStatus, ProviderEvent,
        ProviderFileChangeStatus, ProviderToolCallStatus, ReportedDiffBody, ReportedFileDiff,
        ToolCallInput, ToolCallPictures,
        command_presentation::present_command,
        concise_remote_message, exclusive_count,
        reasoning::{ReasoningSegment, ReasoningSummarySplitter},
        reported_count,
        unified_hunks::hunks,
    },
};

/// What the Session itself says, in line with what the Provider says: the marks the projection
/// reads where a Turn begins, is asked to stop, and settles.
#[derive(Debug)]
pub(super) enum SessionMark {
    /// A Turn began under this selection, ahead of its `session/prompt`.
    TurnBegan(AgentSelection),
    /// The running Turn was asked to stop, ahead of its `session/cancel`.
    TurnInterrupting,
    TurnEnded(TurnEnding),
    /// An interrupt reached a Continuation the Provider began compacting with no Turn running.
    ContinuationInterrupted,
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
#[derive(Debug, Default)]
enum Work {
    #[default]
    Idle,
    /// A Turn is running; `interrupting` once it has been asked to stop.
    Turn { interrupting: bool },
    /// The Provider began compacting with no Turn running, which runs in a Continuation of its
    /// own until the Compaction ends.
    Compacting { compaction_id: String },
}

/// The projection of one ACP session, held for as long as the Session's process runs.
pub(super) struct Projection {
    /// The Provider as the reader names it.
    name: Arc<str>,
    /// The Provider's session, the one whose updates are read; any other's are passed over.
    acp_session_id: String,
    /// The lifetime over which the Provider's cost is one running total.
    reporting_lifetime: String,
    /// What a Continuation the Provider begins runs under: what the last Turn ran under.
    selection: AgentSelection,
    work: Work,
    /// The Agent Message being written, with the `messageId` it was opened under.
    message: Option<Option<String>>,
    reasoning: Option<OpenReasoning>,
    /// How many Reasoning blocks this session has opened, naming each one apart.
    reasoning_blocks: u64,
    /// The Tool Calls of the running Turn or Continuation, by their `toolCallId`.
    tools: HashMap<String, Tool>,
    /// The Compactions of the running Turn or Continuation, by their `compactionId`.
    compactions: HashMap<String, Compaction>,
    /// Compactions whose Continuation an interrupt ended, whose later word is no output.
    abandoned_compactions: HashSet<String>,
    /// The latest Context Fill, and how many readings this session has given.
    fill: Option<ContextFill>,
    fill_readings: u64,
    /// The highest USD cost the Provider has reported over its session, and the one the last
    /// Usage event carried: one reported with no Turn to carry it waits for the next.
    running_cost: Option<Cost>,
    reported_cost: Option<Cost>,
}

struct OpenReasoning {
    activity_id: ProviderActivityId,
    splitter: ReasoningSummarySplitter,
}

struct Compaction {
    before_tokens: Option<u64>,
    /// The Context Fill readings taken before the Compaction began.
    readings_before: u64,
    summary: String,
}

impl Projection {
    pub(super) fn new(
        name: Arc<str>,
        provider_id: &str,
        acp_session_id: String,
        selection: AgentSelection,
    ) -> Self {
        Self {
            name,
            reporting_lifetime: format!("acp:{provider_id}:{acp_session_id}"),
            acp_session_id,
            selection,
            work: Work::Idle,
            message: None,
            reasoning: None,
            reasoning_blocks: 0,
            tools: HashMap::new(),
            compactions: HashMap::new(),
            abandoned_compactions: HashSet::new(),
            fill: None,
            fill_readings: 0,
            running_cost: None,
            reported_cost: None,
        }
    }

    /// What `mark` makes of the Session's Turn.
    pub(super) fn mark(&mut self, mark: SessionMark) -> Vec<ProviderEvent> {
        match mark {
            SessionMark::TurnBegan(selection) => self.turn_began(selection),
            SessionMark::TurnInterrupting => {
                self.turn_interrupting();
                Vec::new()
            }
            SessionMark::TurnEnded(ending) => self.turn_ended(ending),
            SessionMark::ContinuationInterrupted => self.continuation_interrupted(),
        }
    }

    /// Whether a Continuation the Provider began on its own, compacting, is running.
    pub(super) fn is_continuing(&self) -> bool {
        matches!(self.work, Work::Compacting { .. })
    }

    /// A Turn began under `selection`: everything the Provider says from here is its.
    fn turn_began(&mut self, selection: AgentSelection) -> Vec<ProviderEvent> {
        let events = self.close_streams();
        // A Continuation still compacting was interrupted for this Turn to begin, and has
        // settled: what it compacts is no longer its.
        if let Work::Compacting { compaction_id } = std::mem::take(&mut self.work) {
            self.abandoned_compactions.insert(compaction_id);
        }
        self.selection = selection;
        self.work = Work::Turn {
            interrupting: false,
        };
        self.tools.clear();
        self.compactions.clear();
        events
    }

    /// The running Turn has been asked to stop.
    fn turn_interrupting(&mut self) {
        if let Work::Turn { interrupting } = &mut self.work {
            *interrupting = true;
        }
    }

    /// An interrupt reached a Continuation the Provider began compacting: it settles
    /// interrupted, and whatever the Provider says of that Compaction afterwards is passed over.
    fn continuation_interrupted(&mut self) -> Vec<ProviderEvent> {
        let Work::Compacting { compaction_id } = std::mem::take(&mut self.work) else {
            return Vec::new();
        };
        self.abandoned_compactions.insert(compaction_id);
        let mut events = self.close_streams();
        events.push(ProviderEvent::TurnInterrupted);
        self.settle_work();
        events
    }

    /// The running Turn settled as `ending` says.
    fn turn_ended(&mut self, ending: TurnEnding) -> Vec<ProviderEvent> {
        let mut events = self.close_streams();
        let TurnEnding { outcome, usage } = ending;
        if matches!(outcome, TurnOutcome::Unreported) {
            self.work = Work::Idle;
            self.settle_work();
            return events;
        }
        let usage = usage.map(|usage| usage.usage());
        if usage.is_some() || self.running_cost.is_some() {
            events.push(self.usage_event(usage.unwrap_or_default()));
        }
        match outcome {
            TurnOutcome::Stopped(reason) => events.extend(self.stopped(reason)),
            TurnOutcome::Interrupted => events.push(ProviderEvent::TurnInterrupted),
            TurnOutcome::Failed(message) => events.push(ProviderEvent::TurnFailed { message }),
            TurnOutcome::Unreported => {}
        }
        self.work = Work::Idle;
        self.settle_work();
        events
    }

    /// One `session/update` of the Provider's session `session_id`.
    pub(super) fn update(&mut self, session_id: &str, update: SessionUpdate) -> Vec<ProviderEvent> {
        if session_id != self.acp_session_id {
            tracing::debug!(
                provider = %self.name,
                update = update.tag(),
                "passed over a session update naming another session"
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
        let text = match chunk.content {
            ContentBlock::Text { text } => text,
            content => {
                self.pass_over_content("agent message", &content);
                return Vec::new();
            }
        };
        let mut events = self.close_reasoning();
        if text.is_empty() {
            return events;
        }
        let names_another = matches!(
            (&self.message, &chunk.message_id),
            (Some(Some(open)), Some(next)) if open != next
        );
        if names_another {
            events.extend(self.close_message());
        }
        if self.message.is_none() {
            self.message = Some(chunk.message_id);
            events.push(ProviderEvent::AgentMessageStarted);
        }
        events.push(ProviderEvent::AgentMessageDelta { content: text });
        events
    }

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
        let mut events = self.close_streams();
        let (tool, opened) = Tool::open(call);
        events.extend(opened);
        let id = tool.call.tool_call_id.clone();
        let tool = self.tools.entry(id).or_insert(tool);
        events.extend(tool.advance());
        events
    }

    fn tool_call_update(&mut self, update: ToolCallUpdate) -> Vec<ProviderEvent> {
        match self.tools.get_mut(&update.tool_call_id) {
            Some(tool) if tool.settled => {
                tracing::debug!(
                    provider = %self.name,
                    "passed over an update of a tool call that has settled"
                );
                Vec::new()
            }
            Some(tool) => {
                tool.call.merge(update);
                tool.advance()
            }
            // A call the Provider updates before it opens it opens with what the update says.
            None => self.tool_call(ToolCall::from_update(update)),
        }
    }

    // --- Notices ---------------------------------------------------------------------------------

    fn notice(&mut self, notice: Notice) -> Vec<ProviderEvent> {
        // A notice is no output owed a Continuation: outside a Turn there is none to hold it.
        if matches!(self.work, Work::Idle) {
            tracing::debug!(provider = %self.name, "passed over a notice outside any turn");
            return Vec::new();
        }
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

    /// Forgets what the Turn or Continuation that just settled held.
    fn settle_work(&mut self) {
        self.tools.clear();
        self.compactions.clear();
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
        if self
            .running_cost
            .is_some_and(|running| running.nano_usd() >= cost.nano_usd())
        {
            return events;
        }
        self.running_cost = Some(cost);
        // A cost reported between Turns waits for the next to carry it, rather than opening a
        // Continuation of its own.
        if matches!(self.work, Work::Turn { .. }) {
            events.push(self.usage_event(Usage::default()));
        }
        events
    }

    /// The Turn's Usage reading, carrying the running cost where the Provider reports one.
    fn usage_event(&mut self, usage: Usage) -> ProviderEvent {
        self.reported_cost = self.running_cost;
        ProviderEvent::Usage {
            usage,
            cost: self
                .running_cost
                .map(|cost| MeteredCost::reported_subtree(cost, &self.reporting_lifetime)),
            model_shares: Vec::new(),
        }
    }

    // --- Compaction ------------------------------------------------------------------------------

    fn compaction_update(&mut self, update: CompactionUpdate) -> Vec<ProviderEvent> {
        let id = update.compaction_id;
        if self.abandoned_compactions.contains(&id) {
            return Vec::new();
        }
        match update.status {
            CompactionStatus::InProgress => self.compaction_began(id),
            CompactionStatus::Completed => {
                let compaction = self.compactions.remove(&id);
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
                self.compaction_ended(&id, completed, None)
            }
            CompactionStatus::Failed => {
                self.compactions.remove(&id);
                let error = update.error.filter(|error| !error.trim().is_empty());
                let message = self.compaction_failure(error.as_deref());
                let failed = ProviderEvent::CompactionFailed {
                    error: error.map(|error| concise_remote_message(&error, "")),
                };
                self.compaction_ended(&id, failed, Some(message))
            }
            CompactionStatus::Cancelled => {
                self.compactions.remove(&id);
                // Cut off by the interrupt of its Turn, it settles interrupted with the Turn.
                if matches!(self.work, Work::Turn { interrupting: true }) {
                    return Vec::new();
                }
                let failed = ProviderEvent::CompactionFailed {
                    error: Some(format!("{} cancelled the compaction", self.name)),
                };
                let message = self.compaction_failure(None);
                self.compaction_ended(&id, failed, Some(message))
            }
            CompactionStatus::Unknown => {
                tracing::debug!(
                    provider = %self.name,
                    "passed over a compaction update of a status Shaman does not know"
                );
                Vec::new()
            }
        }
    }

    fn compaction_began(&mut self, id: String) -> Vec<ProviderEvent> {
        if self.compactions.contains_key(&id) || self.is_continuing() {
            return Vec::new();
        }
        let mut events = self.close_streams();
        if matches!(self.work, Work::Idle) {
            events.push(ProviderEvent::ContinuationStarted {
                selection: self.selection.clone(),
            });
            self.work = Work::Compacting {
                compaction_id: id.clone(),
            };
        }
        self.compactions.insert(
            id,
            Compaction {
                before_tokens: self.fill.map(|fill| fill.occupied_tokens),
                readings_before: self.fill_readings,
                summary: String::new(),
            },
        );
        events.push(ProviderEvent::CompactionStarted);
        events
    }

    /// Records `ended` for Compaction `id`, and settles the Continuation it ran in, where it ran
    /// in one of its own: failed for `failure`, where there is one, and otherwise completed.
    fn compaction_ended(
        &mut self,
        id: &str,
        ended: ProviderEvent,
        failure: Option<String>,
    ) -> Vec<ProviderEvent> {
        let mut events = self.close_streams();
        let own_continuation =
            matches!(&self.work, Work::Compacting { compaction_id } if compaction_id == id);
        let idle = matches!(self.work, Work::Idle);
        if idle {
            // A Compaction reported with no start, and no Turn: it stands in a Continuation of
            // its own all the same.
            events.push(ProviderEvent::ContinuationStarted {
                selection: self.selection.clone(),
            });
        }
        events.push(ended);
        if own_continuation || idle {
            if self.running_cost != self.reported_cost {
                events.push(self.usage_event(Usage::default()));
            }
            events.push(match failure {
                Some(message) => ProviderEvent::TurnFailed { message },
                None => ProviderEvent::TurnCompleted,
            });
            self.work = Work::Idle;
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
        if let (Some(compaction), ContentBlock::Text { text }) = (
            self.compactions.get_mut(&chunk.compaction_id),
            &chunk.content,
        ) {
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
fn text_of(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl PromptUsage {
    /// The five parts of Usage the answer states, each counted once: cache reads and writes taken
    /// out of the input they are part of, and thought tokens out of the output.
    fn usage(&self) -> Usage {
        Usage {
            fresh_input_tokens: exclusive_count(
                self.input_tokens,
                [self.cached_read_tokens, self.cached_write_tokens],
            ),
            cache_read_tokens: reported_count(self.cached_read_tokens),
            cache_write_tokens: reported_count(self.cached_write_tokens),
            output_tokens: exclusive_count(self.output_tokens, [self.thought_tokens]),
            reasoning_tokens: reported_count(self.thought_tokens),
            native_meter: None,
        }
    }
}

// --- Tool calls ----------------------------------------------------------------------------------

/// The row a Tool Call stands as, chosen as it opens and kept.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Row {
    Command,
    FileChange,
    ToolCall,
}

impl Row {
    fn of(kind: ToolKind) -> Self {
        match kind {
            ToolKind::Execute => Self::Command,
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Self::FileChange,
            ToolKind::Read
            | ToolKind::Search
            | ToolKind::Think
            | ToolKind::Fetch
            | ToolKind::SwitchMode
            | ToolKind::Other => Self::ToolCall,
        }
    }
}

/// One Tool Call of the running Turn, as every update of it so far says it stands.
struct Tool {
    activity_id: ProviderActivityId,
    row: Row,
    /// The kind it opened as, which decides how its files change.
    kind: ToolKind,
    call: ToolCall,
    /// The output streamed so far.
    streamed: String,
    /// A Tool Call row's name and MCP server, fixed as it opens, and how far its input is known:
    /// from its arguments, or only from the title describing it.
    name: String,
    server: Option<String>,
    arguments_known: bool,
    described: bool,
    /// A File Change's files, and the diffs it last proposed.
    changes: Vec<FileChange>,
    proposed: Vec<ReportedFileDiff>,
    settled: bool,
}

impl Tool {
    /// Opens the row `call` stands as, answering the events that open it.
    fn open(call: ToolCall) -> (Self, Vec<ProviderEvent>) {
        let activity_id = ProviderActivityId::new(call.tool_call_id.clone());
        let row = Row::of(call.kind);
        let (server, mcp_name) = mcp_tool(call.meta.as_ref());
        let name = call
            .name
            .clone()
            .filter(|name| !name.is_empty())
            .or(mcp_name)
            .or_else(|| (!call.title.is_empty()).then(|| call.title.clone()))
            .unwrap_or_else(|| "tool".to_owned());
        let mut tool = Self {
            activity_id: activity_id.clone(),
            row,
            kind: call.kind,
            call,
            streamed: String::new(),
            name,
            server,
            arguments_known: false,
            described: false,
            changes: Vec::new(),
            proposed: Vec::new(),
            settled: false,
        };
        let opened = match row {
            Row::Command => {
                let (command, cwd) = command_line(&tool.call);
                ProviderEvent::CommandStarted {
                    activity_id,
                    command,
                    cwd,
                    read: None,
                }
            }
            Row::FileChange => {
                tool.changes = file_changes(tool.kind, &tool.call);
                ProviderEvent::FileChangeStarted {
                    activity_id,
                    changes: tool.changes.clone(),
                }
            }
            Row::ToolCall => {
                let input = tool.input().map(|(input, from_arguments)| {
                    tool.arguments_known = from_arguments;
                    tool.described = !from_arguments;
                    input
                });
                ProviderEvent::ToolCallStarted {
                    activity_id,
                    name: tool.name.clone(),
                    server: tool.server.clone(),
                    input,
                    read: tool.read(),
                }
            }
        };
        (tool, vec![opened])
    }

    /// What the call's latest state says that its row has not yet been told.
    fn advance(&mut self) -> Vec<ProviderEvent> {
        let mut events = Vec::new();
        match self.row {
            // Arguments arriving after the call opened replace whatever stood for them.
            Row::ToolCall if !self.arguments_known => {
                if let Some((input, from_arguments)) = self.input()
                    && (from_arguments || !self.described)
                {
                    self.arguments_known = from_arguments;
                    self.described = !from_arguments;
                    events.push(ProviderEvent::ToolCallInputKnown {
                        activity_id: self.activity_id.clone(),
                        input,
                        read: self.read(),
                    });
                }
            }
            Row::FileChange => {
                let changes = file_changes(self.kind, &self.call);
                if changes != self.changes {
                    self.changes = changes;
                    events.push(ProviderEvent::FileChangeUpdated {
                        activity_id: self.activity_id.clone(),
                        changes: self.changes.clone(),
                    });
                }
                let diffs = reported_diffs(self.kind, &self.call);
                if !is_terminal(self.call.status) && !diffs.is_empty() && diffs != self.proposed {
                    self.proposed = diffs.clone();
                    events.push(ProviderEvent::FileChangeProposed {
                        activity_id: self.activity_id.clone(),
                        diffs,
                    });
                }
            }
            Row::ToolCall | Row::Command => {}
        }
        if self.row != Row::FileChange {
            events.extend(self.output_delta());
        }
        if is_terminal(self.call.status) {
            self.settled = true;
            events.push(self.completion());
        }
        events
    }

    /// What the call's output now appends to what has streamed of it: a replacement that does not
    /// begin with what streamed is a rewrite, and adds nothing.
    fn output_delta(&mut self) -> Option<ProviderEvent> {
        let output = output_text(&self.call.content);
        let appended = output.strip_prefix(self.streamed.as_str())?;
        if appended.is_empty() {
            return None;
        }
        let content = appended.to_owned();
        self.streamed = output;
        let activity_id = self.activity_id.clone();
        Some(match self.row {
            Row::Command => ProviderEvent::CommandOutputDelta {
                activity_id,
                content,
            },
            Row::ToolCall | Row::FileChange => ProviderEvent::ToolCallOutputDelta {
                activity_id,
                content,
            },
        })
    }

    fn completion(&self) -> ProviderEvent {
        let completed = self.call.status == ToolCallStatus::Completed;
        let activity_id = self.activity_id.clone();
        match self.row {
            Row::Command => ProviderEvent::CommandCompleted {
                activity_id,
                status: if completed {
                    ProviderCommandStatus::Completed
                } else {
                    ProviderCommandStatus::Failed
                },
                exit_status: exit_status(self.call.raw_output.as_ref()),
            },
            Row::FileChange => {
                let diffs = reported_diffs(self.kind, &self.call);
                ProviderEvent::FileChangeCompleted {
                    activity_id,
                    status: if completed {
                        ProviderFileChangeStatus::Completed
                    } else {
                        ProviderFileChangeStatus::Failed
                    },
                    // A change not made keeps the diff it proposed (ADR-0085).
                    diffs: (completed && !diffs.is_empty()).then_some(diffs),
                }
            }
            Row::ToolCall => {
                let (omitted_parts, pictures) = returned_parts(&self.call.content);
                ProviderEvent::ToolCallCompleted {
                    activity_id,
                    status: if completed {
                        ProviderToolCallStatus::Completed
                    } else {
                        ProviderToolCallStatus::Failed
                    },
                    omitted_parts,
                    pictures,
                }
            }
        }
    }

    /// A Tool Call row's input, and whether it is read from its arguments: those, or failing
    /// them the title describing the call, where that says more than its name.
    fn input(&self) -> Option<(ToolCallInput, bool)> {
        match &self.call.raw_input {
            Some(arguments) if !arguments.is_null() => Some((
                ToolCallInput::of(self.server.as_deref(), &self.name, arguments),
                true,
            )),
            _ if !self.call.title.is_empty() && self.call.title != self.name => {
                Some((ToolCallInput::described(&self.call.title), false))
            }
            _ => None,
        }
    }

    /// The one file a `read` names, where it names one.
    fn read(&self) -> Option<FileRead> {
        match (self.call.kind, self.call.locations.as_slice()) {
            (ToolKind::Read, [only]) if !only.path.is_empty() => Some(FileRead {
                path: PathBuf::from(&only.path),
                layout: ReadLayout::Plain,
            }),
            _ => None,
        }
    }
}

fn is_terminal(status: ToolCallStatus) -> bool {
    matches!(status, ToolCallStatus::Completed | ToolCallStatus::Failed)
}

/// The MCP server hosting a call and the tool's name there, as a Provider's `_meta` names them:
/// under `mcp` at its top, or under one key of its own, as Gemini CLI's `gemini-cli` does.
fn mcp_tool(meta: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(Value::Object(meta)) = meta else {
        return (None, None);
    };
    let mcp = meta
        .get("mcp")
        .or_else(|| meta.values().find_map(|value| value.get("mcp")));
    let field = |names: [&str; 2]| {
        names
            .iter()
            .find_map(|name| mcp?.get(name)?.as_str())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    (
        field(["server_name", "serverName"]),
        field(["tool_name", "toolName"]),
    )
}

/// The command an `execute` call runs, and the directory it runs in where the call says, read
/// from its arguments' `command` or `cmd`, and `cwd`; a command reported with no directory has
/// any leading change of directory lifted out as one. A call whose arguments name no command
/// stands as its title.
fn command_line(call: &ToolCall) -> (String, Option<PathBuf>) {
    let arguments = call.raw_input.as_ref();
    let command = ["command", "cmd"]
        .iter()
        .find_map(|field| match arguments?.get(field)? {
            Value::String(command) if !command.is_empty() => Some(command.clone()),
            Value::Array(argv) => {
                let argv = argv.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
                (!argv.is_empty()).then(|| {
                    shlex::try_join(argv.iter().copied()).unwrap_or_else(|_| argv.join(" "))
                })
            }
            _ => None,
        });
    let cwd = arguments
        .and_then(|arguments| arguments.get("cwd")?.as_str())
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from);
    match (command, cwd) {
        (Some(command), Some(cwd)) => (command, Some(cwd)),
        (Some(command), None) => {
            let presented = present_command(command);
            (presented.command, presented.cwd)
        }
        (None, _) => (call.title.clone(), None),
    }
}

/// The text a call's content holds, each text block in order, a line apart.
fn output_text(content: &[ToolCallContent]) -> String {
    content
        .iter()
        .filter_map(|entry| match entry {
            ToolCallContent::Content {
                content: ContentBlock::Text { text },
            } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How many parts of a call's result are not text, and the pictures among them (ADR-0088).
fn returned_parts(content: &[ToolCallContent]) -> (u32, ToolCallPictures) {
    let mut omitted = 0_u32;
    let mut pictures = ToolCallPictures::new();
    for entry in content {
        let ToolCallContent::Content { content } = entry else {
            continue;
        };
        match content {
            ContentBlock::Image { data, .. } if !data.is_empty() => pictures.push_image(data),
            ContentBlock::Image { .. } => pictures.push_without_bytes(),
            ContentBlock::Resource { resource } => {
                if let Some(blob) = resource.get("blob").and_then(Value::as_str) {
                    pictures.push_blob(blob);
                }
            }
            ContentBlock::Audio { .. } | ContentBlock::ResourceLink { .. } => {}
            ContentBlock::Text { .. } | ContentBlock::Missing | ContentBlock::Unknown { .. } => {
                continue;
            }
        }
        omitted = omitted.saturating_add(1);
    }
    (omitted, pictures)
}

/// The exit status a command's raw output states, where it states one.
fn exit_status(raw_output: Option<&Value>) -> Option<i32> {
    ["exitCode", "exit_code", "exitStatus", "exit_status"]
        .iter()
        .find_map(|field| raw_output?.get(field)?.as_i64())
        .and_then(|status| i32::try_from(status).ok())
}

/// The files a File Change changes: those its diffs name, or failing any, its locations.
fn file_changes(kind: ToolKind, call: &ToolCall) -> Vec<FileChange> {
    let mut changes = Vec::<FileChange>::new();
    let mut push = |change: FileChange| {
        if !changes.contains(&change) {
            changes.push(change);
        }
    };
    let mut any_diff = false;
    for entry in &call.content {
        if let ToolCallContent::Diff {
            path,
            old_text,
            new_text,
        } = entry
            && !path.is_empty()
        {
            any_diff = true;
            push(diff_change(kind, path, old_text.as_deref(), new_text));
        }
    }
    if any_diff {
        return changes;
    }
    let paths = call
        .locations
        .iter()
        .filter(|location| !location.path.is_empty())
        .map(|location| PathBuf::from(&location.path))
        .collect::<Vec<_>>();
    match (kind, paths.as_slice()) {
        (ToolKind::Move, [from, to]) => push(FileChange::Update {
            path: from.clone(),
            moved_to: Some(to.clone()),
        }),
        (ToolKind::Delete, paths) => paths
            .iter()
            .for_each(|path| push(FileChange::Delete { path: path.clone() })),
        (_, paths) => paths.iter().for_each(|path| {
            push(FileChange::Update {
                path: path.clone(),
                moved_to: None,
            });
        }),
    }
    changes
}

/// What a `diff` says became of its file: deleted, where a deletion leaves it empty; created,
/// where it had no text before; and otherwise updated.
fn diff_change(kind: ToolKind, path: &str, old_text: Option<&str>, new_text: &str) -> FileChange {
    let path = PathBuf::from(path);
    match old_text {
        _ if kind == ToolKind::Delete && new_text.is_empty() => FileChange::Delete { path },
        None => FileChange::Add { path },
        Some(_) => FileChange::Update {
            path,
            moved_to: None,
        },
    }
}

/// The diffs a File Change's `diff` content reports (ADR-0085): a deleted file's whole old text,
/// a created file's whole new text, and an updated file's hunks, built with three lines of
/// context. An update that changes nothing gives no diff.
fn reported_diffs(kind: ToolKind, call: &ToolCall) -> Vec<ReportedFileDiff> {
    call.content
        .iter()
        .filter_map(|entry| {
            let ToolCallContent::Diff {
                path,
                old_text,
                new_text,
            } = entry
            else {
                return None;
            };
            if path.is_empty() {
                return None;
            }
            let change = diff_change(kind, path, old_text.as_deref(), new_text);
            let body = match (&change, old_text) {
                (FileChange::Delete { .. }, old) => {
                    ReportedDiffBody::WholeText(old.clone().unwrap_or_default())
                }
                (_, None) => ReportedDiffBody::WholeText(new_text.clone()),
                (_, Some(old)) => ReportedDiffBody::Hunks(hunks(old, new_text)?),
            };
            Some(ReportedFileDiff { change, body })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::protocol::{ModelId, ProviderId};

    fn projection() -> Projection {
        Projection::new(
            Arc::from("Fake ACP"),
            "fake-acp",
            "s".to_owned(),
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

    #[test]
    fn a_diff_updating_a_file_reports_three_line_hunks_and_one_creating_or_deleting_whole_text() {
        let call = |kind, content: Value| -> ToolCall {
            serde_json::from_value(json!({
                "toolCallId": "c", "kind": kind, "content": content
            }))
            .unwrap()
        };
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n";

        let updated = reported_diffs(
            ToolKind::Edit,
            &call(
                "edit",
                json!([{ "type": "diff", "path": "/w/a", "oldText": old, "newText": new }]),
            ),
        );
        assert_eq!(
            updated,
            vec![ReportedFileDiff {
                change: FileChange::Update {
                    path: PathBuf::from("/w/a"),
                    moved_to: None
                },
                body: ReportedDiffBody::Hunks(
                    "@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n".to_owned()
                ),
            }]
        );
        let created = reported_diffs(
            ToolKind::Edit,
            &call(
                "edit",
                json!([{ "type": "diff", "path": "/w/b", "newText": "new\n" }]),
            ),
        );
        assert_eq!(
            created[0],
            ReportedFileDiff {
                change: FileChange::Add {
                    path: PathBuf::from("/w/b")
                },
                body: ReportedDiffBody::WholeText("new\n".to_owned()),
            }
        );
        let deleted = reported_diffs(
            ToolKind::Delete,
            &call(
                "delete",
                json!([{ "type": "diff", "path": "/w/c", "oldText": "gone\n", "newText": "" }]),
            ),
        );
        assert_eq!(
            deleted[0],
            ReportedFileDiff {
                change: FileChange::Delete {
                    path: PathBuf::from("/w/c")
                },
                body: ReportedDiffBody::WholeText("gone\n".to_owned()),
            }
        );
        let unchanged = reported_diffs(
            ToolKind::Edit,
            &call(
                "edit",
                json!([{ "type": "diff", "path": "/w/d", "oldText": "x\n", "newText": "x\n" }]),
            ),
        );
        assert!(
            unchanged.is_empty(),
            "an update changing nothing gives no diff"
        );
    }

    #[test]
    fn a_command_is_read_from_its_arguments_with_a_leading_change_of_directory_lifted() {
        let call = |raw_input: Value, title: &str| -> ToolCall {
            serde_json::from_value(json!({
                "toolCallId": "c", "kind": "execute", "title": title, "rawInput": raw_input
            }))
            .unwrap()
        };
        let root = if cfg!(windows) { "C:/w" } else { "/w" };
        assert_eq!(
            command_line(&call(
                json!({ "command": format!("cd {root} && cargo test") }),
                "Run"
            )),
            ("cargo test".to_owned(), Some(PathBuf::from(root)))
        );
        assert_eq!(
            command_line(&call(json!({ "cmd": ["ls", "-la", "a b"] }), "Run")),
            ("ls -la 'a b'".to_owned(), None)
        );
        assert_eq!(
            command_line(&call(
                json!({ "command": "cd /x && make", "cwd": root }),
                "Run"
            )),
            ("cd /x && make".to_owned(), Some(PathBuf::from(root))),
            "a directory the call names is the one it runs in, and the command stands whole"
        );
        assert_eq!(
            command_line(&call(Value::Null, "git status --short")),
            ("git status --short".to_owned(), None),
            "with no command among its arguments, its title stands verbatim"
        );
    }

    #[test]
    fn an_mcp_tool_is_named_by_the_server_and_tool_its_meta_gives() {
        assert_eq!(
            mcp_tool(Some(
                &json!({ "gemini-cli": { "mcp": { "server_name": "shaman", "tool_name": "list_providers" } } })
            )),
            (Some("shaman".to_owned()), Some("list_providers".to_owned()))
        );
        assert_eq!(
            mcp_tool(Some(
                &json!({ "mcp": { "serverName": "docs", "toolName": "search" } })
            )),
            (Some("docs".to_owned()), Some("search".to_owned()))
        );
        assert_eq!(mcp_tool(Some(&json!(["no"]))), (None, None));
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

    #[test]
    fn an_update_naming_another_session_is_passed_over() {
        let mut projection = projection();
        projection.turn_began(projection.selection.clone());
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
