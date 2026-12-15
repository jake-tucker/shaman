//! A completed Compaction's reported `after` updates the Session's live Context
//! Fill in the same commit. Copilot can complete a manual compaction without a
//! separate `session.usage_info`. The count belongs to that Compaction alone,
//! so only independent readings fill gaps in earlier Compactions.
//!
//! A count the Provider reported always stands. A side it left out is read
//! from the Session's own Context Fill instead —
//! `before` as last read before the Compaction began, `after` as first read
//! once it Settled — and stays absent where no such reading exists, because a
//! Compaction carries nothing guessed.
//!
//! Every Compaction and every Context Fill reading reaches a Session through
//! its commits, so this fills the fallback in there, the same for every
//! Provider and whichever path recorded the Compaction. Only a Compaction Shaman
//! saw begin takes a `before`: one reported only ending gives no moment to read
//! from. Only a completed one awaits an `after`: one that failed or was stopped
//! freed nothing a reading could measure, and it leaves the reading before it
//! standing for the next attempt. One that was stopped carries no Context Fill
//! at all, and gives up the `before` it took as it began: an interrupt leaves
//! the context as it was, so there is no change for a before → after to
//! describe. A reading taken while a Compaction runs
//! describes neither of its sides, since the Provider may be reading its own
//! summarising call or the context it is rebuilding, but it is still the first
//! reading after any Compaction that settled before it began.
//!
//! What is still owed is read off the Session's own history rather than kept
//! beside it: a completed Compaction with no `after` is one nothing has been
//! read since, because the first reading after it would have measured it. So
//! a Compaction settled before a restart takes the first reading the next
//! process commits, as it would have in this one.

use crate::protocol::{
    Activity, ActivityId, ActivityStatus, ContextFill, SessionChange, SessionSnapshot,
};

/// Fills in, across one commit's `changes` to `snapshot`, each side of a
/// Compaction's Context Fill its Provider left out that a reading can stand in
/// for.
pub(super) fn measure_compactions(snapshot: &SessionSnapshot, changes: &mut Vec<SessionChange>) {
    let reads = changes.iter().any(|change| {
        matches!(
            change,
            SessionChange::ContextFillChanged {
                context_fill: Some(_)
            }
        )
    });
    let mut awaiting_after = if reads {
        awaiting_after(snapshot)
    } else {
        Vec::new()
    };
    let mut last_fill = snapshot.session.context_fill;
    let mut measured = Vec::with_capacity(changes.len());
    for mut change in changes.drain(..) {
        let mut completed = None;
        let mut after = Vec::new();
        match &mut change {
            SessionChange::ActivityAdded {
                activity:
                    Activity::Compaction {
                        id,
                        status,
                        before_tokens,
                        after_tokens,
                        ..
                    },
            } => match status {
                ActivityStatus::Active if before_tokens.is_none() => {
                    *before_tokens = last_fill.map(|fill| fill.occupied_tokens)
                }
                ActivityStatus::Completed => completed = Some((*id, *after_tokens)),
                _ => {}
            },
            // A settle carries the Compaction's whole record, so the `before`
            // it took as it began goes with it wherever the Provider reported
            // none — unless it was stopped, which leaves it nothing to carry.
            SessionChange::CompactionSettled {
                activity_id,
                status,
                before_tokens,
                after_tokens,
                ..
            } => match status {
                ActivityStatus::Interrupted => {
                    *before_tokens = None;
                    *after_tokens = None;
                }
                _ => {
                    if before_tokens.is_none() {
                        *before_tokens = recorded_before(snapshot, *activity_id);
                    }
                    if *status == ActivityStatus::Completed {
                        completed = Some((*activity_id, *after_tokens));
                    }
                }
            },
            SessionChange::ContextFillChanged { context_fill } => {
                last_fill = *context_fill;
                if let Some(after_tokens) = last_fill.map(|fill| fill.occupied_tokens) {
                    after = awaiting_after
                        .drain(..)
                        .map(|activity_id| SessionChange::CompactionAfterMeasured {
                            activity_id,
                            after_tokens,
                        })
                        .collect();
                }
            }
            _ => {}
        }
        measured.push(change);
        measured.extend(after);
        let Some((id, after_tokens)) = completed else {
            continue;
        };
        let Some(occupied_tokens) = after_tokens else {
            awaiting_after.push(id);
            continue;
        };
        if after_tokens != last_fill.map(|fill| fill.occupied_tokens) {
            last_fill = Some(ContextFill {
                occupied_tokens,
                capacity_tokens: last_fill.and_then(|fill| fill.capacity_tokens),
            });
            measured.push(SessionChange::ContextFillChanged {
                context_fill: last_fill,
            });
        }
    }
    *changes = measured;
}

/// Every completed Compaction in `snapshot` still waiting for the Session's
/// next Context Fill reading.
fn awaiting_after(snapshot: &SessionSnapshot) -> Vec<ActivityId> {
    snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::Compaction {
                id,
                status: ActivityStatus::Completed,
                after_tokens: None,
                ..
            } => Some(*id),
            _ => None,
        })
        .collect()
}

/// The `before` the Compaction `activity_id` holds in `snapshot`.
fn recorded_before(snapshot: &SessionSnapshot, activity_id: ActivityId) -> Option<u64> {
    snapshot
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Compaction {
                id, before_tokens, ..
            } if *id == activity_id => *before_tokens,
            _ => None,
        })
}
