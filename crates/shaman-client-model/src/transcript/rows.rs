//! The rows a Client draws a Transcript as: one a unit, in reading order,
//! each with its unit's key and a revision that moves exactly when anything
//! the unit holds does. They are kept in the model beside the plan they are
//! read from, so a Client that builds only the rows in view (a virtual list)
//! asks for a row by its place and finds its key, its revision and its unit
//! without walking the Transcript again.
//!
//! Which rows there are, what each is keyed by and when each must be drawn
//! again are the model's to say; how tall a row is, where the reader is
//! scrolled to and whether they follow the foot are each Client's.

use std::{
    cell::Ref,
    fmt,
    hash::{Hash, Hasher},
};

use shaman_protocol::SessionSnapshot;

use super::{
    PendingPrompt, PlanKey, TranscriptDisclosure, TranscriptFolds, TranscriptPlanner,
    TranscriptUnit, UnitKey, resolved_fold_step,
};
use crate::session::EntryRevisions;

/// One row of a Transcript as a Client draws it: the unit it draws, by key,
/// and that unit's revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TranscriptRow {
    /// The unit's identity across rebuilds, which is the row's: a unit that
    /// grows keeps it.
    pub key: UnitKey,
    pub revision: RowRevision,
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
            let rows = self
                .units(generation, snapshot, provisional, disclosure)
                .iter()
                .map(|unit| TranscriptRow {
                    key: unit.key(),
                    revision: revision_of(unit, generation, revisions, disclosure.folds),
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

/// What a unit's revision is read from: everything it draws from, by how far
/// it has moved.
fn revision_of(
    unit: &TranscriptUnit<'_>,
    generation: u64,
    revisions: &EntryRevisions,
    folds: &TranscriptFolds,
) -> RowRevision {
    let mut hasher = std::hash::DefaultHasher::new();
    generation.hash(&mut hasher);
    hash_unit(unit, revisions, folds, &mut hasher);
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
