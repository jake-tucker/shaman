//! Deciding what is announced about the open Session (E16, `CONTEXT.md`:
//! **Announcement**).
//!
//! Fixed words spoken to a screen reader about the Session currently open in
//! the window — never carrying anything from the Transcript, never speaking
//! as a Message streams, and never announcing another Session (which a
//! Notification speaks for instead):
//!
//! - Politely on a change of the open Session's state: `"Working"`,
//!   `"Finished"`, `"Failed"`, `"Stopped"`.
//! - Assertively when an Intervention arrives in the open Session:
//!   `"Approval needed"`, `"Question asked"`.
//!
//! The model decides which Announcements an event owes, and the desktop app
//! speaks them through Rune's announcer. The TUI ignores them.

use std::collections::HashSet;

use shaman_protocol::{SessionReference, SessionSnapshot, TurnId, TurnStatus};

use crate::{
    approval::{self, InterventionId},
    remotes::RemoteRenames,
};

#[cfg(test)]
mod tests;

/// How urgently a screen reader speaks an [`Announcement`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnnouncementPriority {
    /// Waits for the screen reader to finish what it is saying.
    Polite,
    /// Interrupts what the screen reader is saying.
    Assertive,
}

/// One fixed-word Announcement about the Session open in the window (E16).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Announcement {
    /// The open Session began working.
    Working,
    /// The open Session's latest Turn completed.
    Finished,
    /// The open Session's latest Turn failed.
    Failed,
    /// The open Session's latest Turn was stopped (interrupted).
    Stopped,
    /// An Approval arrived in the open Session.
    ApprovalNeeded,
    /// A Questionnaire arrived in the open Session.
    QuestionAsked,
}

impl Announcement {
    /// Fixed words spoken to a screen reader (E16).
    pub const fn words(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::Finished => "Finished",
            Self::Failed => "Failed",
            Self::Stopped => "Stopped",
            Self::ApprovalNeeded => "Approval needed",
            Self::QuestionAsked => "Question asked",
        }
    }

    /// Whether this Announcement is spoken politely or assertively (E16).
    pub const fn priority(self) -> AnnouncementPriority {
        match self {
            Self::Working | Self::Finished | Self::Failed | Self::Stopped => {
                AnnouncementPriority::Polite
            }
            Self::ApprovalNeeded | Self::QuestionAsked => AnnouncementPriority::Assertive,
        }
    }
}

#[derive(Clone, Debug)]
struct Baseline {
    session: SessionReference,
    working: bool,
    latest_turn: Option<(TurnId, TurnStatus)>,
    known_interventions: HashSet<InterventionId>,
}

/// Tracks the open Session's baseline state and pending Interventions so each
/// state transition and newly arrived Intervention emits its fixed-word
/// [`Announcement`] once.
#[derive(Clone, Debug, Default)]
pub(crate) struct OpenSessionAnnouncements {
    baseline: Option<Baseline>,
}

impl OpenSessionAnnouncements {
    /// Observes the open Session after an event landed, returning any
    /// [`Announcement`]s owed by the transition.
    ///
    /// - Opening or switching to an existing Session establishes the baseline
    ///   silently without announcing prior state.
    /// - A newly created Session (`newly_created == true`) announces its
    ///   initial working or terminal Turn state and any immediately pending
    ///   Interventions.
    /// - While `interventions_held` is true (e.g. its Remote is Unreachable),
    ///   the known-Intervention set is preserved so reconnecting never
    ///   re-announces already-seen Interventions.
    pub(crate) fn observe(
        &mut self,
        reference: Option<&SessionReference>,
        snapshot: Option<&SessionSnapshot>,
        interventions_held: bool,
        newly_created: bool,
    ) -> Vec<Announcement> {
        let (Some(reference), Some(snapshot)) = (reference, snapshot) else {
            self.baseline = None;
            return Vec::new();
        };

        let cur_working = snapshot
            .turns
            .iter()
            .any(|turn| turn.status == TurnStatus::Active);
        let cur_latest_turn = snapshot.turns.last().map(|turn| (turn.id, turn.status));
        let cur_pending = if interventions_held {
            None
        } else {
            Some(approval::pending_interventions(snapshot))
        };

        let same_session = self
            .baseline
            .as_ref()
            .is_some_and(|prev| prev.session == *reference);

        if !same_session {
            let mut out = Vec::new();
            if newly_created {
                if cur_working {
                    out.push(Announcement::Working);
                } else if let Some((_, status)) = cur_latest_turn
                    && let Some(settled) = settled_announcement(status)
                {
                    out.push(settled);
                }
                if let Some(pending) = &cur_pending {
                    for intervention in pending {
                        out.push(intervention_announcement(*intervention));
                    }
                }
            }
            let known_interventions = cur_pending
                .map(|pending| pending.into_iter().collect())
                .unwrap_or_default();
            self.baseline = Some(Baseline {
                session: reference.clone(),
                working: cur_working,
                latest_turn: cur_latest_turn,
                known_interventions,
            });
            return out;
        }

        let prev = self
            .baseline
            .as_mut()
            .expect("same_session requires an existing baseline");
        let mut out = Vec::new();

        // State changes are emitted before Intervention arrivals so that if
        // both land in one event, the more urgent assertive Intervention
        // announcement is last (and wins in a single-slot announcer).
        if !prev.working && cur_working {
            out.push(Announcement::Working);
        } else if !cur_working
            && cur_latest_turn != prev.latest_turn
            && let Some((_, status)) = cur_latest_turn
            && let Some(settled) = settled_announcement(status)
        {
            out.push(settled);
        }

        prev.working = cur_working;
        prev.latest_turn = cur_latest_turn;

        if let Some(pending) = cur_pending {
            for intervention in &pending {
                if !prev.known_interventions.contains(intervention) {
                    out.push(intervention_announcement(*intervention));
                }
            }
            prev.known_interventions = pending.into_iter().collect();
        }

        out
    }

    /// Re-keys the tracked open Session when a Remote is renamed, so the
    /// baseline survives intact without resetting.
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(baseline) = &mut self.baseline {
            renames.apply_reference(&mut baseline.session);
        }
    }
}

const fn settled_announcement(status: TurnStatus) -> Option<Announcement> {
    match status {
        TurnStatus::Completed => Some(Announcement::Finished),
        TurnStatus::Failed => Some(Announcement::Failed),
        TurnStatus::Interrupted => Some(Announcement::Stopped),
        TurnStatus::Active | TurnStatus::Unknown => None,
    }
}

const fn intervention_announcement(id: InterventionId) -> Announcement {
    match id {
        InterventionId::Approval(_) => Announcement::ApprovalNeeded,
        InterventionId::Questionnaire(_) => Announcement::QuestionAsked,
    }
}
