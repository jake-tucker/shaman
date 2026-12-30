//! What of each Session storage does not hold yet, kept beside the Session
//! by the store that holds its history rather than in a copy of its own.
//!
//! A Session's history only grows: a Prompt, Turn, Message, or Activity is
//! added once and moved in place after, and none is ever removed or
//! reordered. A row is therefore named for the Session's whole life by its
//! position, which is also its `row_order`, and what storage lacks of a
//! Session comes in two kinds: the rows past those it holds, which a save
//! inserts, and the rows it holds whose content has moved since, which a save
//! updates in place. A save writes those and the Session's own row, never the
//! rest of its history, so what a save costs follows what moved rather than
//! how long the Session has run.
//!
//! Noting what moved is all a commit does here: nothing is encoded until a
//! save is taken, which reads the Session where it is held, encodes only what
//! storage lacks into rows of its own, and hands those to the writer. A
//! Message streaming in is therefore encoded once per save, never once per
//! chunk, and no second copy of the history is kept for the writer to encode
//! from.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use crate::protocol::{
    Activity, ActivityId, FileChangeDiffs, SessionChange, SessionId, SessionSnapshot,
    SessionTimestamp,
};

use super::{
    SessionSave, StorageError, StoredSubagentIdentity,
    rows::{ActivityRow, MovedPayload, StoredRows},
};

/// One Session as a save reads it where its history is held, borrowed for
/// as long as the save takes to encode what storage lacks of it.
pub(crate) struct SessionRows<'a> {
    pub(crate) settled_at: Option<SessionTimestamp>,
    pub(crate) viewed_at: Option<SessionTimestamp>,
    pub(crate) created_at: SessionTimestamp,
    pub(crate) updated_at: SessionTimestamp,
    pub(crate) snapshot: &'a SessionSnapshot,
    /// The Provider's own identity for the Subagent the Session is, on a
    /// native Subagent's child Session alone.
    pub(crate) subagent_identity: Option<&'a StoredSubagentIdentity>,
    /// Whether the Session is a brokered Subagent's (ADR 0035).
    pub(crate) brokered: bool,
    /// Where the Session's Agent last worked, while it is owed the note of a
    /// Move (ADR 0059).
    pub(crate) moved_from: Option<&'a crate::protocol::ExecutionDirectory>,
    /// The Peers whose words the Session has taken (ADR-0107).
    pub(crate) heard_peers: &'a BTreeSet<String>,
    /// What its Agent is owed of the issues it was started from (ADR-0110).
    pub(crate) issue_context: Option<&'a crate::provider::IssueContext>,
    /// What its Agent is owed of the pull request it was begun on.
    pub(crate) pull_request_context: Option<&'a crate::provider::PullRequestContext>,
    /// The Watches of the pull requests it links, saved with those links
    /// (ADR-0111).
    pub(crate) server_watches: &'a super::StoredServerWatches,
    /// The diffs of its File Changes it holds, by their Activities
    /// (ADR-0085).
    pub(crate) file_diffs: &'a HashMap<ActivityId, HeldDiffs>,
}

/// Whether a save has landed: shared between the Session it was taken from
/// and the writer, which sets it once storage has taken the save.
#[derive(Clone, Debug, Default)]
pub(crate) struct SaveLanded(Arc<AtomicBool>);

impl SaveLanded {
    pub(crate) fn has_landed(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(super) fn mark(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// One File Change's diffs as its Session holds them, from when they are
/// recorded until the save that writes them has landed and the File Change
/// has settled, by when storage is where they are read from (ADR-0085).
#[derive(Debug)]
pub(crate) struct HeldDiffs {
    diffs: FileChangeDiffs,
    /// The latest save taken that writes these diffs; none while they wait
    /// for one.
    saved_by: Option<SaveLanded>,
}

impl HeldDiffs {
    /// Diffs just recorded, which no save has yet been taken to write.
    pub(crate) fn recorded(diffs: FileChangeDiffs) -> Self {
        Self {
            diffs,
            saved_by: None,
        }
    }

    pub(crate) fn diffs(&self) -> &FileChangeDiffs {
        &self.diffs
    }

    /// Notes that `save`, just taken, writes these diffs.
    pub(crate) fn saved_by(&mut self, save: SaveLanded) {
        self.saved_by = Some(save);
    }

    /// Whether storage has taken these diffs, so they may be read from it.
    pub(crate) fn landed(&self) -> bool {
        self.saved_by.as_ref().is_some_and(SaveLanded::has_landed)
    }
}

/// What one Session owes storage: whether it owes a save at all, and which
/// of its rows that save writes. Kept beside the Session by whoever holds
/// its history, which is the one copy a save is encoded from.
///
/// Deferred sessions whose history waits in storage hold `None`, so they do not
/// carry dirty-row tracking collections inline on every record.
#[derive(Debug)]
pub(crate) struct Unsaved(Option<Box<HeldUnsaved>>);

#[derive(Debug)]
struct HeldUnsaved {
    /// Whether the Session owes storage a save.
    owed: bool,
    /// What that save writes. Rows a reading of the Session moved may wait
    /// here while it owes nothing, until something else it owes lands them.
    rows: UnsavedRows,
    /// When the Session last came to owe more: a save waits for a quiet
    /// moment, so a Message streaming in is not encoded at every chunk.
    moved_at: Option<Instant>,
}

impl HeldUnsaved {
    fn owe(&mut self) {
        self.owed = true;
        self.moved_at = Some(Instant::now());
    }
}

impl Unsaved {
    /// A Session whose history is not held, which owes storage nothing.
    pub(crate) fn unheld() -> Self {
        Self(None)
    }

    /// A Session just created, which storage has never held: its first save
    /// writes it whole.
    pub(crate) fn created() -> Self {
        Self(Some(Box::new(HeldUnsaved {
            owed: true,
            rows: UnsavedRows::whole(),
            moved_at: Some(Instant::now()),
        })))
    }

    /// A Session handed over whole at the start, as a test fixture is, whose
    /// shape in storage is not this process's to know: it owes nothing until
    /// it moves, and its first save then writes it whole.
    pub(crate) fn handed_over() -> Self {
        Self(Some(Box::new(HeldUnsaved {
            owed: false,
            rows: UnsavedRows::whole(),
            moved_at: None,
        })))
    }

    /// A Session just read back from storage as `snapshot` stands, save for
    /// the Activities at `recovered_activities`, which the reading moved
    /// without a change saying so: those land with whatever the Session next
    /// owes storage, and never on their own (ADR 0022).
    pub(crate) fn hydrated(
        snapshot: &SessionSnapshot,
        recovered_activities: impl IntoIterator<Item = usize>,
    ) -> Self {
        let mut rows = UnsavedRows::stored(snapshot);
        rows.moved_activities(recovered_activities);
        Self(Some(Box::new(HeldUnsaved {
            owed: false,
            rows,
            moved_at: None,
        })))
    }

    /// Whether the Session owes storage a save.
    pub(crate) fn owes_save(&self) -> bool {
        self.0.as_ref().is_some_and(|held| held.owed)
    }

    /// When the Session last came to owe more, while it owes a save.
    pub(crate) fn moved_at(&self) -> Option<Instant> {
        self.0
            .as_ref()
            .and_then(|held| held.moved_at.filter(|_| held.owed))
    }

    /// Notes a committed revision: the rows `changes` moved, given where each
    /// landed as [`crate::session_projection::ValidatedChanges::apply`]
    /// answers, and the Session's own row, which every revision moves.
    pub(crate) fn note(&mut self, changes: &[SessionChange], landed: &[Option<usize>]) {
        let Some(held) = self.0.as_deref_mut() else {
            return;
        };
        held.rows.note(changes, landed);
        held.owe();
    }

    /// Notes that the Session's own row moved without a revision — whether it
    /// is set aside, or when it was viewed. One whose history is not held
    /// drops it, as storage never held a Session it is told of after deleting
    /// it.
    pub(crate) fn note_summary(&mut self) {
        let Some(held) = self.0.as_deref_mut() else {
            return;
        };
        held.owe();
    }

    /// Notes that what is stored with the Session's links moved without a
    /// revision: what the Watch of one remembers.
    pub(crate) fn note_links(&mut self) {
        let Some(held) = self.0.as_deref_mut() else {
            return;
        };
        held.rows.links = true;
        held.owe();
    }

    /// Has the Session's next save write it whole, because storage was found
    /// holding something other than what was last saved of it. Nothing about
    /// the Session moved, so a save waiting for it to go quiet need not wait
    /// longer for this.
    pub(crate) fn rewrite_whole(&mut self) {
        let Some(held) = self.0.as_deref_mut() else {
            return;
        };
        held.rows = UnsavedRows::whole();
        held.owed = true;
    }

    /// Whether a row added to the Session can stand in storage on its own:
    /// not where its next save writes it whole, as a Session handed over
    /// whose shape in storage is not this process's to know.
    pub(crate) fn takes_added_rows(&self) -> bool {
        self.0.as_ref().is_some_and(|held| !held.rows.is_whole())
    }

    /// Notes that storage took the Session's next Activity with its location
    /// — one past those it held, in its Transcript — where it
    /// [takes added rows](Self::takes_added_rows); otherwise the Session owes
    /// the save that writes it whole, with that Activity among it.
    pub(crate) fn activity_added_with_location(&mut self) {
        let Some(held) = self.0.as_deref_mut() else {
            return;
        };
        if held.rows.is_whole() {
            held.owe();
        } else {
            held.rows.stored.activities += 1;
            held.rows.stored.transcript += 1;
        }
    }

    /// Notes that storage took a settling of one of the Session's Activities
    /// with its location, where it [takes added
    /// rows](Self::takes_added_rows); otherwise the Session owes the save that
    /// writes it whole, with that settling among it.
    pub(crate) fn activity_settled_with_location(&mut self) {
        if let Some(held) = self.0.as_deref_mut()
            && held.rows.is_whole()
        {
            held.owe();
        }
    }

    /// Encodes what storage lacks of the Session `session` reads into a save of
    /// its own, and owes nothing from then on: `None` where nothing is owed.
    /// Only the rows that moved are encoded, from borrows of the one copy of
    /// the Session, which is never cloned. A Session that cannot be encoded
    /// keeps owing what it did.
    pub(crate) fn take(
        &mut self,
        session: SessionRows<'_>,
    ) -> Result<Option<SessionSave>, StorageError> {
        let Some(held) = self.0.as_deref_mut() else {
            return Ok(None);
        };
        if !held.owed {
            return Ok(None);
        }
        let rows = StoredRows::from_session(&session, &held.rows)?;
        held.rows.saved(session.snapshot);
        held.owed = false;
        held.moved_at = None;
        Ok(Some(SessionSave {
            rows,
            landed: SaveLanded::default(),
        }))
    }
}

/// The row of the Activity a Session adds next, encoded to land in the one
/// transaction that changes where the Session stands, rather than with a
/// later save: a Move's record, which no crash may leave behind the Move.
pub(crate) struct AddedActivity(pub(super) ActivityRow);

impl AddedActivity {
    /// The row of `activity`, about to take its place after everything
    /// `snapshot` holds.
    pub(crate) fn next_of(
        snapshot: &SessionSnapshot,
        activity: &Activity,
    ) -> Result<Self, StorageError> {
        ActivityRow::next_of(snapshot, activity).map(Self)
    }
}

/// The row of an Activity storage holds, as it stands once settled, encoded
/// to land in the one transaction that changes where the Session stands: the
/// pending Move a change of location applies, fails, or gives up.
pub(crate) struct SettledActivity(pub(super) MovedPayload);

impl SettledActivity {
    /// The row of `activity`, one of `session_id`'s.
    pub(crate) fn of(session_id: SessionId, activity: &Activity) -> Result<Self, StorageError> {
        Ok(Self(MovedPayload {
            id: activity.id().to_string(),
            payload: ActivityRow::payload(session_id, activity)?,
        }))
    }
}

/// What storage takes in the one transaction that lands a change of where a
/// Session stands: where its Agent last worked while it is owed the note of a
/// Move, and the Activity added or settled recording a Move.
pub(crate) struct LocationLanding {
    pub(crate) moved_from: Option<crate::protocol::ExecutionDirectory>,
    pub(crate) added: Option<AddedActivity>,
    pub(crate) settled: Option<SettledActivity>,
}

impl LocationLanding {
    /// A change of location that records no Move, its Agent still owed
    /// whatever note `moved_from` says.
    pub(crate) const fn keeping(moved_from: Option<crate::protocol::ExecutionDirectory>) -> Self {
        Self {
            moved_from,
            added: None,
            settled: None,
        }
    }
}

/// How many of each kind of row a Session holds, and how long its Transcript
/// is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct RowCounts {
    pub(super) prompts: usize,
    pub(super) turns: usize,
    pub(super) messages: usize,
    pub(super) activities: usize,
    pub(super) transcript: usize,
}

impl RowCounts {
    fn of(snapshot: &SessionSnapshot) -> Self {
        Self {
            prompts: snapshot.prompts.len(),
            turns: snapshot.turns.len(),
            messages: snapshot.messages.len(),
            activities: snapshot.activities.len(),
            transcript: snapshot.transcript.len(),
        }
    }
}

/// What the next save of one Session must write for storage to hold it as
/// it stands where it is held.
#[derive(Debug)]
pub(super) struct UnsavedRows {
    /// Whether the save writes the Session whole, replacing whatever storage
    /// holds of it: a Session storage has never held, or one whose stored
    /// shape the writer cannot vouch for.
    whole: bool,
    /// How many of each row storage holds. A row at or past these is new to
    /// storage, and the save inserts it.
    stored: RowCounts,
    /// The positions of rows storage holds whose content has moved since it
    /// took them, which the save updates in place.
    pub(super) prompts: BTreeSet<usize>,
    pub(super) turns: BTreeSet<usize>,
    pub(super) messages: BTreeSet<usize>,
    pub(super) activities: BTreeSet<usize>,
    /// The File Changes whose diffs were replaced since storage took them,
    /// new to storage or not: a File Change's diffs are written whole,
    /// wherever its row stands.
    pub(super) file_diffs: HashSet<ActivityId>,
    /// Whether the Session's links, to issues or pull requests, or what was
    /// last read of a pull request changed since storage took them.
    pub(super) links: bool,
}

impl UnsavedRows {
    /// A Session storage holds exactly as `snapshot` stands.
    pub(super) fn stored(snapshot: &SessionSnapshot) -> Self {
        Self {
            whole: false,
            stored: RowCounts::of(snapshot),
            prompts: BTreeSet::new(),
            turns: BTreeSet::new(),
            messages: BTreeSet::new(),
            activities: BTreeSet::new(),
            file_diffs: HashSet::new(),
            links: false,
        }
    }

    /// A Session whose next save writes it whole.
    pub(super) fn whole() -> Self {
        Self {
            whole: true,
            stored: RowCounts::default(),
            prompts: BTreeSet::new(),
            turns: BTreeSet::new(),
            messages: BTreeSet::new(),
            activities: BTreeSet::new(),
            file_diffs: HashSet::new(),
            links: false,
        }
    }

    pub(super) fn is_whole(&self) -> bool {
        self.whole
    }

    /// How many of each row storage holds; nothing, where the save writes
    /// the Session whole.
    pub(super) fn stored_counts(&self) -> RowCounts {
        if self.whole {
            RowCounts::default()
        } else {
            self.stored
        }
    }

    /// Notes the Activities at `positions`, which storage holds but which a
    /// reading of the Session moved without any change saying so.
    pub(super) fn moved_activities(&mut self, positions: impl IntoIterator<Item = usize>) {
        if self.whole {
            return;
        }
        self.activities.extend(
            positions
                .into_iter()
                .filter(|&position| position < self.stored.activities),
        );
    }

    /// Notes the rows `changes` moved, given where each landed as
    /// [`crate::session_projection::land_update`] answers. A row a change
    /// added needs no noting: it lies past those storage holds.
    pub(super) fn note(&mut self, changes: &[SessionChange], landed: &[Option<usize>]) {
        if self.whole {
            return;
        }
        debug_assert_eq!(changes.len(), landed.len());
        self.links |= changes.iter().any(|change| {
            matches!(
                change,
                SessionChange::LinkedIssuesChanged { .. }
                    | SessionChange::LinkedPullRequestsChanged { .. }
            )
        });
        self.file_diffs
            .extend(changes.iter().filter_map(|change| match change {
                SessionChange::FileChangeDiffSummaryChanged { activity_id, .. } => {
                    Some(*activity_id)
                }
                _ => None,
            }));
        for (change, &position) in changes.iter().zip(landed) {
            let (Some(position), Some(table)) = (position, moved_row(change)) else {
                continue;
            };
            let (moved, stored) = match table {
                Table::Prompts => (&mut self.prompts, self.stored.prompts),
                Table::Turns => (&mut self.turns, self.stored.turns),
                Table::Messages => (&mut self.messages, self.stored.messages),
                Table::Activities => (&mut self.activities, self.stored.activities),
            };
            if position < stored {
                moved.insert(position);
            }
        }
    }

    /// Notes that storage now holds the Session exactly as `snapshot` stands.
    pub(super) fn saved(&mut self, snapshot: &SessionSnapshot) {
        *self = Self::stored(snapshot);
    }
}

/// A table of a Session's history.
enum Table {
    Prompts,
    Turns,
    Messages,
    Activities,
}

/// The table holding the row `change` moves in place, where it moves one.
/// Every kind is named, so a new one has to say what it moves.
fn moved_row(change: &SessionChange) -> Option<Table> {
    match change {
        SessionChange::PromptDeliveryChanged { .. }
        | SessionChange::PromptSkillsRebound { .. }
        | SessionChange::PromptStatusChanged { .. }
        | SessionChange::PromptWithdrawn { .. }
        | SessionChange::PromptRefused { .. }
        | SessionChange::PromptTaken { .. } => Some(Table::Prompts),
        SessionChange::TurnAgentChanged { .. }
        | SessionChange::SubagentAgentChanged { .. }
        | SessionChange::TurnUsageChanged { .. }
        | SessionChange::TurnOutputObserved { .. }
        | SessionChange::TurnStatusChanged { .. } => Some(Table::Turns),
        SessionChange::MessageContentAppended { .. }
        | SessionChange::MessageModelChanged { .. }
        | SessionChange::MessageTruncated { .. }
        | SessionChange::MessageCompleted { .. }
        | SessionChange::MessagePicturesRead { .. }
        | SessionChange::MessageSuperseded { .. } => Some(Table::Messages),
        SessionChange::QuestionnaireAccepted { .. }
        | SessionChange::ModelCallRecorded { .. }
        | SessionChange::QuestionnaireSettled { .. }
        | SessionChange::DecisionAccepted { .. }
        | SessionChange::ApprovalSettled { .. }
        | SessionChange::ApprovalFollowUpFailed { .. }
        | SessionChange::CommandOutputAppended { .. }
        | SessionChange::CommandOutputTruncated { .. }
        | SessionChange::CommandStatusChanged { .. }
        | SessionChange::FileChangeUpdated { .. }
        | SessionChange::FileChangeStatusChanged { .. }
        | SessionChange::FileChangeDiffSummaryChanged { .. }
        | SessionChange::ToolCallInputChanged { .. }
        | SessionChange::ToolCallOutputAppended { .. }
        | SessionChange::ToolCallOutputTruncated { .. }
        | SessionChange::ToolCallStatusChanged { .. }
        | SessionChange::ReasoningTitleChanged { .. }
        | SessionChange::ReasoningContentAppended { .. }
        | SessionChange::ReasoningContentTruncated { .. }
        | SessionChange::ReasoningStatusChanged { .. }
        | SessionChange::SubagentDescriptionChanged { .. }
        | SessionChange::SubagentModelChanged { .. }
        | SessionChange::SubagentStatusChanged { .. }
        | SessionChange::CompactionSettled { .. }
        | SessionChange::MoveSettled { .. }
        | SessionChange::CompactionAfterMeasured { .. } => Some(Table::Activities),
        // A row added lies past those storage holds; everything else moves
        // the Session's own row, which every save writes, or nothing stored.
        SessionChange::PromptAdded { .. }
        | SessionChange::TurnAdded { .. }
        | SessionChange::MessageAdded { .. }
        | SessionChange::ActivityAdded { .. }
        | SessionChange::WorkspaceChanged { .. }
        | SessionChange::Moved { .. }
        | SessionChange::TitleChanged { .. }
        | SessionChange::TitlePendingChanged { .. }
        | SessionChange::ContextFillChanged { .. }
        | SessionChange::PromptCacheChanged { .. }
        | SessionChange::AgentSelectionChanged { .. }
        | SessionChange::AgentSelectionAvailabilityChanged { .. }
        | SessionChange::ApprovalPostureChanged { .. }
        | SessionChange::LinkedIssuesChanged { .. }
        | SessionChange::LinkedPullRequestsChanged { .. }
        | SessionChange::AttachmentsDescribed { .. }
        | SessionChange::SubagentInterventionsChanged { .. }
        | SessionChange::SubagentUsageChanged { .. }
        | SessionChange::TotalCostChanged { .. }
        | SessionChange::SessionWorkingChanged { .. }
        | SessionChange::SessionMonitoringChanged { .. }
        | SessionChange::SessionWatchesChanged { .. }
        | SessionChange::SessionRunningSubagentsChanged { .. }
        | SessionChange::SessionWaitingOnSubagentsChanged { .. }
        | SessionChange::ToolCallProgressChanged { .. }
        | SessionChange::CurrentModelChanged { .. }
        | SessionChange::SessionStatusChanged { .. }
        | SessionChange::QueuedDelegationsChanged { .. }
        | SessionChange::Unknown => None,
    }
}
