//! The rows a Client draws a Transcript as, in reading order: one a unit, but
//! for a Turn Fold's work. A fold's own row holds its marker and, while it
//! stands open, the work it opens onto up to the first entry it keeps outside
//! it (a steer, a Route, the answer); each later run of that work has a row of
//! its own after what broke it, there open or shut and holding nothing while
//! the fold stands shut. So a fold opens and shuts by those rows growing and
//! shrinking, never by rows coming and going, no row's key moves as it does,
//! and the Transcript keeps the order things happened in. Each row has a key
//! and a revision that moves exactly when anything its units hold does. They
//! are kept in the model beside the plan they are read from, so a Client that
//! builds only the rows in view (a virtual list) asks for a row by its place
//! and finds its key, its revision and its units without walking the
//! Transcript again.
//!
//! Which rows there are, what each is keyed by and when each must be drawn
//! again are the model's to say; how tall a row is, where the reader is
//! scrolled to and whether they follow the foot are each Client's.

use std::{
    cell::Ref,
    fmt,
    hash::{Hash, Hasher},
};

use shaman_protocol::{ActivityId, MessageRole, SessionSnapshot, TurnId};

use super::{
    FoldRun, FoldRunStart, PendingPrompt, PlanKey, TranscriptDisclosure, TranscriptFolds,
    TranscriptPlanner, TranscriptUnit, UnitKey, resolved_fold_step,
};
use crate::session::EntryRevisions;
use crate::visuals::{SessionVisuals, may_mention_visual_uri, placed_visual_ids_in_message};

/// One row of a Transcript as a Client draws it: the units it draws, its key
/// and their revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptRow {
    pub key: RowKey,
    pub revision: RowRevision,
    /// Where its units' places begin among every row's, and how many it
    /// holds: one; a Turn Fold's marker and, while it stands open, the work
    /// it opens onto before what it keeps outside it; or a later run of that
    /// work, none while the fold stands shut (see
    /// [`TranscriptRows::units_of`]).
    first: usize,
    count: usize,
}

/// The Transcript row and unit keys to scroll to after revealing an Activity's
/// row (opening whatever Turn Fold and Group hid it).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RevealedActivity {
    /// The virtual row holding the Activity (its own row, or the Turn Fold /
    /// later FoldRun row that disclosed it).
    pub row_key: RowKey,
    /// The Activity's own unit key inside that row.
    pub unit_key: UnitKey,
}

/// A row's identity across rebuilds.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RowKey {
    /// A row named by its first unit: a unit that grows keeps it, and a Turn
    /// Fold's row is its marker's whether it stands open or shut.
    Unit(UnitKey),
    /// A run of a Turn Fold's work after its first, named by the entry that
    /// begins it: there while the fold is, open or shut.
    FoldRun(UnitKey),
}

impl From<UnitKey> for RowKey {
    fn from(key: UnitKey) -> Self {
        Self::Unit(key)
    }
}

/// A row's key as text, for a Client whose toolkit keys what it draws by a
/// string: a unit's row is spelled as its unit, and a run's after the entry
/// that begins it.
impl fmt::Display for RowKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit(key) => key.fmt(formatter),
            Self::FoldRun(first) => write!(formatter, "fold-run-{first}"),
        }
    }
}

/// What a unit draws from, as one value: a digest of how far each entry it
/// holds has moved, the step its Fold stands at, how a Group stands and the
/// generation of what is drawn. It differs whenever any of those moves — an
/// entry changed by the Session's stream, a Fold or a Group opened, what is
/// drawn replaced whole — so a drawing kept by key and revision is never one
/// of what the unit no longer is; and it stays equal while none moves, so a
/// drawing kept against it is drawn again only when it must be. Being a
/// digest it orders nothing: two revisions are only the same or not.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RowRevision(u64);

/// Which keys the rows hold, as one value that moves whenever a key changes
/// other than by rows appended at the foot (see
/// [`TranscriptRows::keys_version`]).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct KeysVersion(u64);

/// The rows of one Transcript, in reading order: the foot, where a Turn
/// streams in, is the last.
#[derive(Clone, Debug, Default)]
pub struct TranscriptRows {
    rows: Vec<TranscriptRow>,
    /// The places among the Transcript's units each row holds, row by row.
    units: Vec<usize>,
    keys_version: KeysVersion,
}

impl TranscriptRows {
    /// Every row, in reading order.
    pub fn rows(&self) -> &[TranscriptRow] {
        &self.rows
    }

    /// How many rows there are.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row at `index`, in reading order.
    pub fn get(&self, index: usize) -> Option<&TranscriptRow> {
        self.rows.get(index)
    }

    /// Where `row`'s units stand among the Transcript's units, in the order
    /// it draws them: the places
    /// [`crate::client::ClientModel::read_transcript_unit`] finds each by.
    pub fn units_of(&self, row: &TranscriptRow) -> &[usize] {
        &self.units[row.first..row.first + row.count]
    }

    /// Moves whenever the rows' keys change other than by rows appended at
    /// the foot: a row removed, replaced or put in another order, as a Turn
    /// folding away, a Group opening or a Prompt delivered as the Message it
    /// became do. A Client keeping its own bookkeeping by key reads every key
    /// again only when this moves, and only the rows appended otherwise.
    pub fn keys_version(&self) -> KeysVersion {
        self.keys_version
    }
}

/// The rows as kept, with what they were read from.
#[derive(Clone, Debug, Default)]
pub(super) struct KeptRows {
    key: Option<RowsKey>,
    rows: TranscriptRows,
}

/// Everything the rows are read from: the plan's own inputs, the Fold axis,
/// which moves a row's revision though never which rows there are, and the
/// Prompts not yet delivered at the foot. The entries' revisions move only as
/// the snapshot's revision does, which the plan's key names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RowsKey {
    plan: PlanKey,
    folds_stamp: u64,
    provisional: u64,
    file_diffs: u64,
    unreachable: bool,
}

impl TranscriptPlanner {
    /// The rows `snapshot` is drawn as under `disclosure`, its entries having
    /// moved as `revisions` says, with `provisional` — the Prompts not yet
    /// delivered — at the foot, kept until any of those moves. `generation`
    /// is the one a Client moves whenever it replaces the snapshot.
    pub fn rows(
        &self,
        generation: u64,
        snapshot: &SessionSnapshot,
        revisions: &EntryRevisions,
        provisional: &[&PendingPrompt],
        disclosure: TranscriptDisclosure<'_>,
    ) -> Ref<'_, TranscriptRows> {
        self.rows_with_diffs(
            generation,
            snapshot,
            revisions,
            provisional,
            disclosure,
            0,
            false,
            |_| 0,
        )
    }

    /// As [`Self::rows`], also reflecting the File Change diffs cached for
    /// the open Session and whether its Remote is Unreachable, so only the
    /// affected File Change row moves its revision when a diff lands or fails.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rows_with_diffs(
        &self,
        generation: u64,
        snapshot: &SessionSnapshot,
        revisions: &EntryRevisions,
        provisional: &[&PendingPrompt],
        disclosure: TranscriptDisclosure<'_>,
        file_diffs: u64,
        unreachable: bool,
        diff_version: impl Fn(ActivityId) -> u64,
    ) -> Ref<'_, TranscriptRows> {
        let key = RowsKey {
            plan: PlanKey::of(generation, snapshot, disclosure),
            folds_stamp: disclosure.folds.stamp(),
            provisional: provisional_digest(provisional),
            file_diffs,
            unreachable,
        };
        if self.rows.borrow().key != Some(key) {
            let units = self.units(generation, snapshot, provisional, disclosure);
            let session_visuals = SessionVisuals::of(snapshot);
            let fold_runs = self.with_plan(generation, snapshot, disclosure, |plan| {
                plan.fold_runs.clone()
            });
            let mut places = Vec::with_capacity(units.len());
            let rows = rows_of(&units, &fold_runs)
                .into_iter()
                .map(|(key, run, held)| {
                    let mut hasher = std::hash::DefaultHasher::new();
                    generation.hash(&mut hasher);
                    run.hash(&mut hasher);
                    for &at in &held {
                        hash_unit(
                            &units[at],
                            revisions,
                            disclosure.folds,
                            &session_visuals,
                            unreachable,
                            &diff_version,
                            &mut hasher,
                        );
                    }
                    let row = TranscriptRow {
                        key,
                        revision: RowRevision(hasher.finish()),
                        first: places.len(),
                        count: held.len(),
                    };
                    places.extend(held);
                    row
                })
                .collect::<Vec<_>>();
            let mut kept = self.rows.borrow_mut();
            let appended = kept.key.is_some()
                && rows.len() >= kept.rows.rows.len()
                && kept
                    .rows
                    .rows
                    .iter()
                    .zip(&rows)
                    .all(|(was, is)| was.key == is.key);
            if !appended {
                kept.rows.keys_version = KeysVersion(kept.rows.keys_version.0.wrapping_add(1));
            }
            kept.rows.rows = rows;
            kept.rows.units = places;
            kept.key = Some(key);
        }
        Ref::map(self.rows.borrow(), |kept| &kept.rows)
    }

    /// The unit the row at `index` draws, as [`Self::rows`] reads them from
    /// the same inputs: a row's unit is found by its place without walking
    /// the Transcript again.
    pub fn unit<'a>(
        &self,
        generation: u64,
        snapshot: &'a SessionSnapshot,
        provisional: &[&'a PendingPrompt],
        disclosure: TranscriptDisclosure<'_>,
        index: usize,
    ) -> Option<TranscriptUnit<'a>> {
        self.with_plan(generation, snapshot, disclosure, |plan| {
            match plan.units.get(index) {
                Some(unit) => unit.resolve(snapshot),
                None => provisional
                    .get(index - plan.units.len())
                    .map(|pending| TranscriptUnit::Provisional(pending)),
            }
        })
    }
}

/// Each row in reading order: its key, the run of a fold's work it stands
/// for where it stands for one, and the places of the units it holds. A unit
/// is a row of its own, but for a Turn Fold standing open, whose row holds its
/// marker and the units its fold disclosed straight after it; each later run
/// of a fold's work (`runs`, in order) has a row where it begins, holding the
/// units disclosed there while the fold stands open and none while it stands
/// shut. What a fold keeps outside it stands as a row of its own between, so
/// the rows keep the order things happened in and no key moves as a fold
/// opens or shuts.
fn rows_of(
    units: &[TranscriptUnit<'_>],
    runs: &[FoldRun],
) -> Vec<(RowKey, Option<FoldRunStart>, Vec<usize>)> {
    let mut held = vec![false; units.len()];
    let mut rows = Vec::with_capacity(units.len() + runs.len());
    let mut runs = runs.iter().peekable();
    for at in 0..=units.len() {
        while let Some(run) = runs.next_if(|run| run.at == at) {
            let taken = if run.start.folded {
                Vec::new()
            } else {
                members(units, &mut held, at, run.start.turn_id)
            };
            rows.push((RowKey::FoldRun(run.start.first), Some(run.start), taken));
        }
        let Some(unit) = units.get(at) else {
            break;
        };
        if held[at] {
            continue;
        }
        let mut row = vec![at];
        if let TranscriptUnit::TurnFold(marker) = unit
            && !marker.folded
        {
            row.extend(members(units, &mut held, at + 1, marker.turn_id));
        }
        rows.push((unit.key().into(), None, row));
    }
    rows
}

/// The places of the units of `turn_id`'s fold disclosed in an unbroken run
/// from `from`, none of them held by a row yet, which they now are.
fn members(
    units: &[TranscriptUnit<'_>],
    held: &mut [bool],
    from: usize,
    turn_id: TurnId,
) -> Vec<usize> {
    let mut taken = Vec::new();
    for (at, unit) in units.iter().enumerate().skip(from) {
        match unit {
            TranscriptUnit::TurnMember(inner) if !held[at] && turn_of(inner) == Some(turn_id) => {
                held[at] = true;
                taken.push(at);
            }
            _ => break,
        }
    }
    taken
}

/// The Turn a unit an open Turn Fold disclosed belongs to.
fn turn_of(unit: &TranscriptUnit<'_>) -> Option<TurnId> {
    match unit {
        TranscriptUnit::Message(message, _) => Some(message.turn_id),
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            activity.turn_id()
        }
        TranscriptUnit::Group { members, .. } => members.first()?.turn_id(),
        TranscriptUnit::TurnMember(inner) => turn_of(inner),
        TranscriptUnit::TurnFold(marker) => Some(marker.turn_id),
        TranscriptUnit::UnplacedVisual { turn_id, .. } => Some(*turn_id),
        TranscriptUnit::Provisional(_) => None,
    }
}

fn hash_unit(
    unit: &TranscriptUnit<'_>,
    revisions: &EntryRevisions,
    folds: &TranscriptFolds,
    session_visuals: &SessionVisuals,
    unreachable: bool,
    diff_version: &impl Fn(ActivityId) -> u64,
    hasher: &mut impl Hasher,
) {
    std::mem::discriminant(unit).hash(hasher);
    match unit {
        TranscriptUnit::Message(message, _) => {
            revisions.message(message.id).hash(hasher);
            // Only a Message binding an Attachment presents its description.
            if !message.attachments.is_empty() {
                revisions.attachments().hash(hasher);
            }
            if message.role == MessageRole::Agent
                && !session_visuals.is_empty()
                && may_mention_visual_uri(&message.content)
            {
                let mut ids: Vec<_> =
                    placed_visual_ids_in_message(&message.content, session_visuals)
                        .into_iter()
                        .collect();
                ids.sort();
                ids.hash(hasher);
            }
        }
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            revisions.activity(activity.id()).hash(hasher);
            resolved_fold_step(folds, activity).hash(hasher);
            if matches!(activity, shaman_protocol::Activity::FileChange { .. }) {
                diff_version(activity.id()).hash(hasher);
                unreachable.hash(hasher);
            }
        }
        TranscriptUnit::Group {
            kind,
            members,
            expanded,
        } => {
            kind.hash(hasher);
            expanded.hash(hasher);
            members.len().hash(hasher);
            for member in members {
                member.id().hash(hasher);
                revisions.activity(member.id()).hash(hasher);
            }
        }
        TranscriptUnit::TurnMember(inner) => {
            hash_unit(
                inner,
                revisions,
                folds,
                session_visuals,
                unreachable,
                diff_version,
                hasher,
            );
        }
        TranscriptUnit::TurnFold(marker) => {
            marker.hash(hasher);
            revisions.turn(marker.turn_id).hash(hasher);
        }
        TranscriptUnit::Provisional(pending) => hash_pending(pending, hasher),
        TranscriptUnit::UnplacedVisual {
            turn_id,
            activity,
            visual,
        } => {
            turn_id.hash(hasher);
            activity.id().hash(hasher);
            revisions.activity(activity.id()).hash(hasher);
            visual.visual_id.hash(hasher);
        }
    }
}

/// A Prompt not yet delivered is the client's own and moves only as its text
/// grows, its Attachments are bound or who sent it is learned.
fn hash_pending(pending: &PendingPrompt, hasher: &mut impl Hasher) {
    pending.prompt.id.hash(hasher);
    pending.prompt.text.len().hash(hasher);
    pending.prompt.attachments.len().hash(hasher);
    pending.author.hash(hasher);
}

fn provisional_digest(provisional: &[&PendingPrompt]) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    provisional.len().hash(&mut hasher);
    for pending in provisional {
        hash_pending(pending, &mut hasher);
    }
    hasher.finish()
}

/// A unit's key as text: the one spelling of it, for a Client whose toolkit
/// keys what it draws by a string and for whatever finds a row by its key. Each
/// kind names itself, so no two units ever share one.
impl fmt::Display for UnitKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(id) => write!(formatter, "message-{id}"),
            Self::Activity(id) => write!(formatter, "activity-{id}"),
            Self::Subagent { row, .. } => write!(formatter, "subagent-{row}"),
            Self::SidekickMessage { message, .. } => {
                write!(formatter, "sidekick-message-{message}")
            }
            Self::SidekickPrompt { prompt, .. } => write!(formatter, "sidekick-prompt-{prompt}"),
            Self::SidekickAnswer { row, .. } => write!(formatter, "sidekick-answer-{row}"),
            Self::Group(id) => write!(formatter, "group-{id}"),
            Self::TurnFoldAfterSteer(id, message) => write!(formatter, "turn-fold-{id}-{message}"),
            Self::TurnFold(id) => write!(formatter, "turn-fold-{id}"),
            Self::Provisional(id) => write!(formatter, "provisional-{id}"),
            Self::UnplacedVisual(id) => write!(formatter, "unplaced-visual-{id}"),
        }
    }
}

#[cfg(test)]
mod tests;
