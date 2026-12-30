//! How far each entry of an open Session's Transcript has moved since its
//! snapshot landed: what a Client drawing the Transcript row by row keys its
//! drawing of each row on, so a row is drawn again exactly when what it holds
//! moved.

use std::collections::HashMap;

use shaman_protocol::{ActivityId, MessageId, SessionChange, SessionRevision, TurnId};

/// The revision at which each Message, Activity and Turn of a Session last
/// moved, by an update of its stream, since the snapshot it was projected
/// from landed. An entry nothing has moved since then stands at none, which
/// reads as `0`; a fresh snapshot starts every entry afresh, which is why a
/// Client keys a drawing on these beside the generation the model moves as
/// it replaces what is drawn whole.
#[derive(Clone, Debug, Default)]
pub struct EntryRevisions {
    messages: HashMap<MessageId, u64>,
    activities: HashMap<ActivityId, u64>,
    turns: HashMap<TurnId, u64>,
    /// The revision at which the Session last described its Attachments,
    /// which every Message binding one presents.
    attachments: u64,
}

impl EntryRevisions {
    /// The revision at which the Message `id` last moved.
    pub fn message(&self, id: MessageId) -> u64 {
        self.messages.get(&id).copied().unwrap_or(0)
    }

    /// The revision at which the Activity `id` last moved.
    pub fn activity(&self, id: ActivityId) -> u64 {
        self.activities.get(&id).copied().unwrap_or(0)
    }

    /// The revision at which the Turn `id` last moved.
    pub fn turn(&self, id: TurnId) -> u64 {
        self.turns.get(&id).copied().unwrap_or(0)
    }

    /// The revision at which the Session last described its Attachments.
    pub fn attachments(&self) -> u64 {
        self.attachments
    }

    /// Takes what `changes`, landed as `revision`, moved.
    pub(crate) fn take(&mut self, changes: &[SessionChange], revision: SessionRevision) {
        for change in changes {
            match Moved::by(change) {
                Moved::Message(id) => {
                    self.messages.insert(id, revision.0);
                }
                Moved::Activity(id) => {
                    self.activities.insert(id, revision.0);
                }
                Moved::Turn(id) => {
                    self.turns.insert(id, revision.0);
                }
                Moved::Attachments => self.attachments = revision.0,
                Moved::NoEntry => {}
            }
        }
    }
}

/// The entry of the Transcript a change moves, where it moves one already
/// there. A change adding an entry moves none: the entry is new, and a row
/// drawing it is a new row.
enum Moved {
    Message(MessageId),
    Activity(ActivityId),
    Turn(TurnId),
    /// The Attachments described, which every Message binding one presents.
    Attachments,
    /// The Session as a whole, a Prompt, or nothing a Transcript entry holds.
    NoEntry,
}

impl Moved {
    /// What `change` moves. Every kind is named, with no catch-all, so a kind
    /// added to the protocol is a question the compiler asks here: an entry a
    /// change moves and this misses would keep the drawing it had.
    fn by(change: &SessionChange) -> Self {
        match change {
            SessionChange::MessageContentAppended { message_id, .. }
            | SessionChange::MessageModelChanged { message_id, .. }
            | SessionChange::MessageTruncated { message_id }
            | SessionChange::MessageCompleted { message_id }
            // What became of each picture the Message names is the Message's, whether a row draws it yet or not.
            | SessionChange::MessagePicturesRead { message_id, .. }
            | SessionChange::MessageSuperseded { message_id } => Self::Message(*message_id),
            SessionChange::MoveSettled { activity_id, .. }
            | SessionChange::ModelCallRecorded { activity_id, .. }
            | SessionChange::QuestionnaireAccepted { activity_id }
            | SessionChange::QuestionnaireSettled { activity_id, .. }
            | SessionChange::DecisionAccepted { activity_id }
            | SessionChange::ApprovalSettled { activity_id, .. }
            | SessionChange::ApprovalFollowUpFailed { activity_id, .. }
            | SessionChange::CommandOutputAppended { activity_id, .. }
            | SessionChange::CommandOutputTruncated { activity_id }
            | SessionChange::CommandStatusChanged { activity_id, .. }
            | SessionChange::FileChangeUpdated { activity_id, .. }
            | SessionChange::FileChangeStatusChanged { activity_id, .. }
            | SessionChange::FileChangeDiffSummaryChanged { activity_id, .. }
            | SessionChange::ToolCallInputChanged { activity_id, .. }
            | SessionChange::ToolCallProgressChanged { activity_id, .. }
            | SessionChange::ToolCallOutputAppended { activity_id, .. }
            | SessionChange::ToolCallOutputTruncated { activity_id }
            | SessionChange::ToolCallStatusChanged { activity_id, .. }
            | SessionChange::ReasoningTitleChanged { activity_id, .. }
            | SessionChange::ReasoningContentAppended { activity_id, .. }
            | SessionChange::ReasoningContentTruncated { activity_id }
            | SessionChange::ReasoningStatusChanged { activity_id, .. }
            | SessionChange::SubagentDescriptionChanged { activity_id, .. }
            | SessionChange::SubagentModelChanged { activity_id, .. }
            | SessionChange::SubagentStatusChanged { activity_id, .. }
            | SessionChange::CompactionSettled { activity_id, .. }
            | SessionChange::CompactionAfterMeasured { activity_id, .. } => {
                Self::Activity(*activity_id)
            }
            SessionChange::TurnAgentChanged { turn_id, .. }
            | SessionChange::SubagentAgentChanged { turn_id, .. }
            | SessionChange::TurnUsageChanged { turn_id, .. }
            | SessionChange::TurnOutputObserved { turn_id, .. }
            | SessionChange::CurrentModelChanged { turn_id, .. }
            | SessionChange::TurnStatusChanged { turn_id, .. } => Self::Turn(*turn_id),
            SessionChange::AttachmentsDescribed { .. } => Self::Attachments,
            SessionChange::MessageAdded { .. }
            | SessionChange::ActivityAdded { .. }
            | SessionChange::TurnAdded { .. }
            | SessionChange::WorkspaceChanged { .. }
            | SessionChange::Moved { .. }
            | SessionChange::PromptSkillsRebound { .. }
            | SessionChange::TitleChanged { .. }
            | SessionChange::TitlePendingChanged { .. }
            | SessionChange::ContextFillChanged { .. }
            | SessionChange::PromptCacheChanged { .. }
            | SessionChange::AgentSelectionChanged { .. }
            | SessionChange::AgentSelectionAvailabilityChanged { .. }
            | SessionChange::ApprovalPostureChanged { .. }
            | SessionChange::LinkedIssuesChanged { .. }
            | SessionChange::PromptAdded { .. }
            | SessionChange::PromptDeliveryChanged { .. }
            | SessionChange::PromptStatusChanged { .. }
            | SessionChange::PromptWithdrawn { .. }
            // A refused steer leaves the Transcript's foot for the queue, which
            // no row of the Transcript draws; the Error saying why is a row
            // of its own, added beside it.
            | SessionChange::PromptRefused { .. }
            | SessionChange::PromptTaken { .. }
            | SessionChange::SubagentInterventionsChanged { .. }
            | SessionChange::SubagentUsageChanged { .. }
            | SessionChange::TotalCostChanged { .. }
            | SessionChange::SessionWorkingChanged { .. }
            | SessionChange::SessionMonitoringChanged { .. }
            | SessionChange::SessionWatchesChanged { .. }
            | SessionChange::SessionRunningSubagentsChanged { .. }
            | SessionChange::SessionWaitingOnSubagentsChanged { .. }
            | SessionChange::SessionStatusChanged { .. }
            | SessionChange::QueuedDelegationsChanged { .. }
            | SessionChange::LinkedPullRequestsChanged { .. }
            | SessionChange::Unknown => Self::NoEntry,
        }
    }
}
