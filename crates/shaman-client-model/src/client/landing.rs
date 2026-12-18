//! A Session landing on the main view, and the tick, as the model takes them.
//!
//! A landing is two steps, which the entrance runs back to back: taking the
//! event ([`ClientModel::take_landing`]) and settling what it came to
//! ([`ClientModel::settle_landing`]). A Client with work of its own on a
//! landing — the TUI's on a Session hydrating, which syncs its completion of
//! the draft in view before the Prompt it sent from the Landing carries that
//! draft over — runs the two steps itself with its work between them, and
//! nothing else.

use std::{collections::HashSet, time::Instant};

use shaman_protocol::{Activity, ActivityId, SessionSnapshot};

use super::ClientModel;
use crate::{
    events::SessionEvent,
    moves::{directory_name, move_pending_acknowledgement},
    session::{SessionEventTaken, UpdateRefused},
    transcript::{Grouping, TranscriptDisclosure, TranscriptVisibility, streams_live_output},
};

impl ClientModel {
    /// The first step of a landing: lets go of a claim the event answers,
    /// takes the event on the open Session, and says in the composer line
    /// what a Move it settles came to. A Client with work of its own on
    /// letting go of a claim does it beforehand, while
    /// [`Self::session_event_releases_claim`] answers that it will.
    pub fn take_landing(
        &mut self,
        event: SessionEvent,
    ) -> Result<SessionEventTaken, UpdateRefused> {
        let is_refreshing = matches!(event, SessionEvent::Refreshing);
        let taken = self.take_session_event(event)?;
        let open_origin = self.open_origin().clone();
        if is_refreshing {
            self.set_session_refreshing(open_origin, true);
        } else if taken.landed {
            self.set_session_refreshing(open_origin, false);
        }
        if !taken.landed {
            return Ok(taken);
        }
        if taken.hydrated.is_some() {
            self.clear_composer_line();
            return Ok(taken);
        }
        // Once a Move has settled however it did, what was said of it
        // waiting no longer holds; and one that could not apply is told to
        // whoever is viewing the Session, beside the row recording it.
        if taken.moves_settled_to.iter().any(|destination| {
            self.composer_line() == Some(move_pending_acknowledgement(destination).as_str())
        }) {
            self.clear_composer_line();
        }
        if let Some(failure) = &taken.move_failed {
            self.say(format!(
                "The move to {} failed: {}",
                directory_name(&failure.destination),
                failure
                    .error
                    .as_deref()
                    .unwrap_or("Shaman could not apply it")
            ));
        }
        Ok(taken)
    }

    /// The first step of the Session the route attached to landing: what its
    /// stream sends is taken again from here, and the snapshot is taken as a
    /// landing is. The Session attached is the one to report Viewed, where it
    /// is a root: a Subagent's is never reported so.
    pub fn take_attached(
        &mut self,
        snapshot: SessionSnapshot,
    ) -> Result<SessionEventTaken, UpdateRefused> {
        self.unblock_session_events();
        let root = !snapshot.session.is_subagent();
        let mut taken = self.take_landing(SessionEvent::snapshot(snapshot))?;
        taken.viewed = taken
            .hydrated
            .as_ref()
            .filter(|_| root)
            .map(|hydrated| hydrated.reference.clone());
        Ok(taken)
    }

    /// The second step of a landing, once a Client's own work on it is done:
    /// the live outputs it shows are sighted at the moment `facts` gives, the
    /// growth of any no longer live is let go, what this Client asked of the
    /// Session is settled against it, and the composer's mode gives the keys
    /// back where what held them no longer stands.
    pub fn settle_landing(&mut self, taken: &SessionEventTaken, moment: Instant) {
        if !taken.landed {
            return;
        }
        self.sight_live_outputs(moment);
        self.reconcile_submissions(taken);
        self.settle_composer_mode(moment);
    }

    /// Records the first sighting of every Active Command and Tool Call the
    /// open Session shows, forgets those that settled or left, and lets go of
    /// the growth of any no longer live.
    fn sight_live_outputs(&mut self, moment: Instant) {
        let active = self
            .open
            .snapshot()
            .into_iter()
            .flat_map(|snapshot| &snapshot.activities)
            .filter(|activity| streams_live_output(activity))
            .map(Activity::id)
            .collect::<HashSet<ActivityId>>();
        self.live_outputs.sight(&active, moment);
        if let Some(reference) = self.open.reference().cloned() {
            self.hold_view(reference)
                .retain_automatic_promotions(&active);
        }
    }

    /// The tick: every live output shown long enough to be watched grows, and
    /// an interrupt's confirmation left too long gives the keys back.
    pub(crate) fn take_tick(&mut self, moment: Instant) {
        self.promote_aged_live_outputs(moment);
        self.settle_composer_mode(moment);
    }

    fn promote_aged_live_outputs(&mut self, moment: Instant) {
        let Some(threshold_ms) = self.settings.transcript.command_auto_expand.after_millis() else {
            return;
        };
        let (Some(snapshot), Some(view)) = (
            self.open.snapshot(),
            self.open
                .reference()
                .and_then(|reference| self.views.get(reference)),
        ) else {
            return;
        };
        // Only a promotion still owed is left to decide. An Activity already
        // carrying an override — the promotion an earlier tick made, or a Fold
        // step the reader set by hand, which no promotion overrides — has had
        // its answer, so a long-running Command costs nothing per tick once it
        // has grown.
        let ready = self
            .live_outputs
            .aged(moment, threshold_ms)
            .filter(|activity_id| view.can_auto_promote(*activity_id))
            .collect::<Vec<_>>();
        if ready.is_empty() {
            return;
        }
        // Only a member the reader can see grows: a Command hidden in a
        // collapsed Group stays hidden, and grows once the reader opens the
        // Group it is in. Until then its promotion stays owed, and the reading
        // that keeps it waiting is kept with it rather than planned again
        // each tick.
        let visible = view.read(|folds, groups, turns| {
            self.transcript_plan.live_outputs(
                self.transcript_generation,
                snapshot,
                TranscriptDisclosure {
                    folds,
                    groups,
                    turns,
                    visibility: TranscriptVisibility::of(&self.settings.transcript),
                    grouping: Grouping::of(&self.settings.transcript),
                },
            )
        });
        for activity_id in ready.into_iter().filter(|id| visible.contains(id)) {
            // Peek is the live-tail presentation for an Active Command or
            // Tool Call; Expanded remains reserved for manual disclosure.
            view.auto_promote(activity_id);
        }
    }
}
