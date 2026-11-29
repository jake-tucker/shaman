//! The rows a Client draws a Transcript as, in reading order: one a unit, but
//! for a Turn Fold standing open, whose one row holds its marker and the work
//! it opens onto, so it opens and shuts as one row rather than as rows coming
//! and going, and no row's key moves as it does. Each has its first unit's key
//! and a revision that moves exactly when anything its units hold does. They are kept in the model beside the
//! plan they are read from, so a Client that builds only the rows in view (a
//! virtual list) asks for a row by its place and finds its key, its revision
//! and its units without walking the Transcript again.
//!
//! Which rows there are, what each is keyed by and when each must be drawn
//! again are the model's to say; how tall a row is, where the reader is
//! scrolled to and whether they follow the foot are each Client's.

use std::{
    cell::Ref,
    fmt,
    hash::{Hash, Hasher},
};

use shaman_protocol::{SessionSnapshot, TurnId};

use super::{
    PendingPrompt, PlanKey, TranscriptDisclosure, TranscriptFolds, TranscriptPlanner,
    TranscriptUnit, UnitKey, resolved_fold_step,
};
use crate::session::EntryRevisions;

/// One row of a Transcript as a Client draws it: the units it draws, by its
/// first one's key, and their revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptRow {
    /// The identity across rebuilds of the row's first unit, which is the
    /// row's: a unit that grows keeps it, and a Turn Fold's row is its
    /// marker's whether it stands open or shut.
    pub key: UnitKey,
    pub revision: RowRevision,
    /// Where its units' places begin among every row's, and how many it
    /// holds: one, or a Turn Fold standing open and the work it opens onto
    /// (see [`TranscriptRows::units_of`]).
    first: usize,
    count: usize,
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
    folds: u64,
    provisional: u64,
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
        let key = RowsKey {
            plan: PlanKey::of(generation, snapshot, disclosure),
            folds: disclosure.folds.fingerprint(),
            provisional: provisional_digest(provisional),
        };
        if self.rows.borrow().key != Some(key) {
            let units = self.units(generation, snapshot, provisional, disclosure);
            let mut places = Vec::with_capacity(units.len());
            let rows = rows_of(&units)
                .into_iter()
                .map(|held| {
                    let row = TranscriptRow {
                        key: units[held[0]].key(),
                        revision: revision_of(
                            held.iter().map(|&at| &units[at]),
                            generation,
                            revisions,
                            disclosure.folds,
                        ),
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

/// The places of the units each row holds, row by row in reading order: each
/// unit a row of its own, but for a Turn Fold standing open, whose row holds
/// its marker and every unit its fold disclosed after it, up to the next
/// Turn's marker. What its fold keeps outside it, the Turn's answer and a
/// steer among its work, stands as a row of its own where it stands, open or
/// shut, so opening and shutting a fold moves no row's key.
fn rows_of(units: &[TranscriptUnit<'_>]) -> Vec<Vec<usize>> {
    let mut held = vec![false; units.len()];
    let mut rows = Vec::with_capacity(units.len());
    for (at, unit) in units.iter().enumerate() {
        if held[at] {
            continue;
        }
        let mut row = vec![at];
        if let TranscriptUnit::TurnFold(marker) = unit
            && !marker.folded
        {
            for (member, unit) in units.iter().enumerate().skip(at + 1) {
                match unit {
                    TranscriptUnit::TurnFold(_) => break,
                    TranscriptUnit::TurnMember(inner) if turn_of(inner) == Some(marker.turn_id) => {
                        held[member] = true;
                        row.push(member);
                    }
                    _ => {}
                }
            }
        }
        rows.push(row);
    }
    rows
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
        TranscriptUnit::Provisional(_) => None,
    }
}

/// What a row's revision is read from: everything its units draw from, by how
/// far it has moved.
fn revision_of<'a>(
    units: impl Iterator<Item = &'a TranscriptUnit<'a>>,
    generation: u64,
    revisions: &EntryRevisions,
    folds: &TranscriptFolds,
) -> RowRevision {
    let mut hasher = std::hash::DefaultHasher::new();
    generation.hash(&mut hasher);
    for unit in units {
        hash_unit(unit, revisions, folds, &mut hasher);
    }
    RowRevision(hasher.finish())
}

fn hash_unit(
    unit: &TranscriptUnit<'_>,
    revisions: &EntryRevisions,
    folds: &TranscriptFolds,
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
        }
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            revisions.activity(activity.id()).hash(hasher);
            resolved_fold_step(folds, activity).hash(hasher);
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
        TranscriptUnit::TurnMember(inner) => hash_unit(inner, revisions, folds, hasher),
        TranscriptUnit::TurnFold(marker) => {
            marker.hash(hasher);
            revisions.turn(marker.turn_id).hash(hasher);
        }
        TranscriptUnit::Provisional(pending) => hash_pending(pending, hasher),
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
            Self::Subsession { row, .. } => write!(formatter, "subsession-{row}"),
            Self::SidekickMessage { message, .. } => {
                write!(formatter, "sidekick-message-{message}")
            }
            Self::SidekickPrompt { prompt, .. } => write!(formatter, "sidekick-prompt-{prompt}"),
            Self::SidekickAnswer { row, .. } => write!(formatter, "sidekick-answer-{row}"),
            Self::Group(id) => write!(formatter, "group-{id}"),
            Self::TurnFold(id) => write!(formatter, "turn-fold-{id}"),
            Self::Provisional(id) => write!(formatter, "provisional-{id}"),
        }
    }
}

#[cfg(test)]
mod tests;
