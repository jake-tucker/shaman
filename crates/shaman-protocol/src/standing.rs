//! How a listed Session reads: its Standing, and whether it stands among the
//! settled. Both are derived wherever Sessions are listed rather than stored,
//! and every listing reads them here — the Sidebar's shelves and Rails, and a
//! Sidekick's `list_sessions` — so what a Sidekick is told of a Session is
//! what the user sees of it.

use serde::{Deserialize, Serialize};

use super::{AutoSettle, SessionListItem, SessionTimestamp, TurnStatus};

/// What a listed Session says about its work: its Standing. The ordering is
/// part of the reading: when more than one input applies, the first variant
/// here is the one the Session presents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionStanding {
    /// An Intervention waits on the reader, carrying what waits so its words
    /// can say which kind; one Standing whatever the kind.
    NeedsIntervention(Waiting),
    Working,
    Failed,
    /// Nothing is Working, but a Watch the Agent left running may still wake
    /// it. It ranks below Failed so an unseen failure is not hidden by the
    /// waiting it left behind, and gives way to it once the failure is Viewed.
    Monitoring,
    Done,
}

/// What waits on the reader: how many Approvals await a Decision and how many
/// Questionnaires await an Answer. Where something is said to wait and both
/// are none, the reader was not told on what: an older Server says only
/// that something waits.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Waiting {
    /// How many Approvals await a Decision.
    #[serde(default)]
    pub approvals: u32,
    /// How many Questionnaires await an Answer.
    #[serde(default)]
    pub questionnaires: u32,
}

/// Which kind of Intervention waits, as the words for it choose.
enum Owed {
    Approval,
    Answer,
    /// Both kinds, or a kind not told.
    You,
}

impl Waiting {
    /// What waits in `inputs`, its Subagents' at any depth included.
    pub fn in_inputs(inputs: &super::SessionStandingInputs) -> Self {
        Self::counted(
            inputs.pending_approval_count(),
            inputs.pending_questionnaire_count(),
        )
    }

    /// What `approvals` Approvals and `questionnaires` Questionnaires waiting
    /// make, each count saturating at the largest a reader is told.
    pub fn counted(approvals: usize, questionnaires: usize) -> Self {
        Self {
            approvals: u32::try_from(approvals).unwrap_or(u32::MAX),
            questionnaires: u32::try_from(questionnaires).unwrap_or(u32::MAX),
        }
    }

    /// Whether nothing waits, or nothing is known of what does: what a tree's
    /// entries leave off the wire.
    pub const fn is_empty(&self) -> bool {
        self.approvals == 0 && self.questionnaires == 0
    }

    /// What waits in either.
    #[must_use]
    pub const fn and(self, other: Self) -> Self {
        Self {
            approvals: self.approvals.saturating_add(other.approvals),
            questionnaires: self.questionnaires.saturating_add(other.questionnaires),
        }
    }

    const fn owed(self) -> Owed {
        match (self.approvals, self.questionnaires) {
            (1.., 0) => Owed::Approval,
            (0, 1..) => Owed::Answer,
            _ => Owed::You,
        }
    }

    /// What it needs of the reader, as "Explorer needs …" ends it:
    /// "approval" while only Approvals wait, "an answer" while only
    /// Questionnaires do, and "you" while both do or the kind is not known.
    pub const fn needs(self) -> &'static str {
        match self.owed() {
            Owed::Approval => "approval",
            Owed::Answer => "an answer",
            Owed::You => "you",
        }
    }

    /// What a row waiting on the reader says: "Needs approval",
    /// "Needs an answer" or "Needs you", as [`Self::needs`] chooses.
    pub const fn words(self) -> &'static str {
        match self.owed() {
            Owed::Approval => "Needs approval",
            Owed::Answer => "Needs an answer",
            Owed::You => "Needs you",
        }
    }
}

/// The facts from which a Session's Standing is read.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StandingReading {
    /// What waits on the reader in the Session, its Subagents' included.
    pub waiting: Waiting,
    pub working: bool,
    pub failed: bool,
    pub monitoring: bool,
    pub done: bool,
}

impl StandingReading {
    /// The facts `session`'s listing carries. A Session Shaman could not read
    /// carries none of them, and so reads no Standing at all.
    pub fn of(session: &SessionListItem) -> Self {
        let Some(summary) = session.readable() else {
            return Self::default();
        };
        let inputs = &summary.standing_inputs;
        Self {
            waiting: Waiting::in_inputs(inputs),
            working: summary.session.working_since.is_some(),
            failed: inputs.latest_turn_settled_as(TurnStatus::Failed),
            monitoring: summary.session.monitoring_since.is_some(),
            done: inputs.latest_turn_settled_as(TurnStatus::Completed),
        }
    }

    /// The facts as a reader who has the Session open reads them. Opening is
    /// itself a Client's Viewed report, so the outcome readings — Failed and
    /// Done — clear optimistically while the Server's stamped moment makes its
    /// round trip; live readings still describe work and stay.
    pub const fn viewed(self) -> Self {
        Self {
            failed: false,
            done: false,
            ..self
        }
    }

    /// The facts of two Sessions read as one row's: whatever holds of either.
    /// A row standing for more than one Session — a Sidekick's Session
    /// carrying the Subsessions it hides — reads this way, so it presents the
    /// highest-precedence Standing among them.
    pub const fn alongside(self, other: Self) -> Self {
        Self {
            waiting: self.waiting.and(other.waiting),
            working: self.working || other.working,
            failed: self.failed || other.failed,
            monitoring: self.monitoring || other.monitoring,
            done: self.done || other.done,
        }
    }

    /// The Standing these facts present, by the precedence
    /// [`SessionStanding`] lists, or nothing where none applies.
    pub const fn standing(self) -> Option<SessionStanding> {
        if !self.waiting.is_empty() {
            Some(SessionStanding::NeedsIntervention(self.waiting))
        } else if self.working {
            Some(SessionStanding::Working)
        } else if self.failed {
            Some(SessionStanding::Failed)
        } else if self.monitoring {
            Some(SessionStanding::Monitoring)
        } else if self.done {
            Some(SessionStanding::Done)
        } else {
            None
        }
    }
}

impl SessionListItem {
    /// The Standing this Session presents wherever it is listed.
    pub fn standing(&self) -> Option<SessionStanding> {
        StandingReading::of(self).standing()
    }
}

impl AutoSettle {
    /// Whether `session` stands among the settled as of `now`.
    ///
    /// Two things settle one and only the first is written down. The reader's
    /// own say-so is stamped on the Session by the server and always wins.
    /// Settling on its own is derived here, from the Session's last activity
    /// and this Setting: nothing is stored for it, no clock has to fire for
    /// it, and work that moves is active again at the very next reading.
    pub fn settles(self, session: &SessionListItem, now: SessionTimestamp) -> bool {
        session.settled_at().is_some() || self.left_alone(session, now)
    }

    /// Whether `session` has been left alone long enough, as of `now`, to
    /// settle itself.
    ///
    /// The idle is measured from the Session's last activity, so this asks
    /// after work there was: a Session nothing has moved since it was made has
    /// set nothing aside — the reader made it and it is theirs to prompt — and
    /// a Session Shaman could not read has no activity it can see, which is the
    /// same reason it is never settled by the marker either. A Session Working
    /// or Monitoring is not done however long ago it last moved — a long Turn
    /// or a Watch can outlast the threshold without any output — so it is
    /// never left alone.
    pub fn left_alone(self, session: &SessionListItem, now: SessionTimestamp) -> bool {
        self.idle_millis()
            .is_some_and(|idle| session.left_alone_for(idle, now))
    }
}

impl SessionListItem {
    /// Whether this Session has been left alone for `idle` milliseconds as of
    /// `now`, as [`AutoSettle::left_alone`] reads it under a Setting of that
    /// many: for a reader whose threshold is not a whole number of days, as a
    /// test's is.
    pub fn left_alone_for(&self, idle: u64, now: SessionTimestamp) -> bool {
        self.left_alone_since()
            .is_some_and(|moved| now.0.saturating_sub(moved.0) >= idle)
    }

    /// When this Session was last left alone, from which its idle is counted:
    /// its last activity, and none where it has none a reader can see — it
    /// never moved since it was made, it could not be read — or it is Working
    /// or Monitoring, which is not done however long ago it last moved.
    pub fn left_alone_since(&self) -> Option<SessionTimestamp> {
        let last_activity = self.updated_at();
        (self.readable().is_some()
            && last_activity != self.created_at()
            && self.working_since().is_none()
            && self.monitoring_since().is_none())
        .then_some(last_activity)
    }
}

#[cfg(test)]
mod tests {
    use super::{SessionStanding, StandingReading, Waiting};

    const ONE_APPROVAL: Waiting = Waiting {
        approvals: 1,
        questionnaires: 0,
    };

    #[test]
    fn what_waits_is_said_by_its_kind_however_many_wait() {
        let cases = [
            ((1, 0), "Needs approval"),
            ((3, 0), "Needs approval"),
            ((0, 1), "Needs an answer"),
            ((0, 2), "Needs an answer"),
            ((1, 1), "Needs you"),
            ((2, 3), "Needs you"),
        ];
        for ((approvals, questionnaires), words) in cases {
            let waiting = Waiting {
                approvals,
                questionnaires,
            };
            assert_eq!(waiting.words(), words, "{waiting:?}");
        }
    }

    #[test]
    fn what_waits_unknown_needs_the_reader_without_saying_on_what() {
        assert_eq!(Waiting::default().words(), "Needs you");
    }

    #[test]
    fn a_change_from_a_server_that_says_only_that_something_waits_needs_the_reader() {
        let session_id = crate::SessionId::new();
        let older = serde_json::json!({
            "type": "needs_intervention_changed",
            "session_id": session_id,
            "needs_intervention": true,
        });
        let crate::SubagentTreeChange::NeedsInterventionChanged {
            needs_intervention,
            waiting,
            ..
        } = serde_json::from_value(older).expect("an older Server's change reads")
        else {
            panic!("the change it sent");
        };
        assert!(needs_intervention);
        assert_eq!(waiting, Waiting::default());
        assert_eq!(waiting.words(), "Needs you");
    }

    #[test]
    fn a_reading_with_anything_waiting_needs_intervention_for_what_waits() {
        let reading = StandingReading {
            waiting: Waiting {
                approvals: 1,
                questionnaires: 2,
            },
            working: true,
            ..StandingReading::default()
        };
        assert_eq!(
            reading.standing(),
            Some(SessionStanding::NeedsIntervention(Waiting {
                approvals: 1,
                questionnaires: 2,
            }))
        );
    }

    #[test]
    fn readings_alongside_each_other_wait_on_what_either_does() {
        let asking = StandingReading {
            waiting: Waiting {
                approvals: 0,
                questionnaires: 1,
            },
            ..StandingReading::default()
        };
        let approving = StandingReading {
            waiting: ONE_APPROVAL,
            ..StandingReading::default()
        };
        assert_eq!(
            asking.alongside(approving).standing(),
            Some(SessionStanding::NeedsIntervention(Waiting {
                approvals: 1,
                questionnaires: 1,
            }))
        );
    }

    #[test]
    fn a_standing_is_read_by_its_full_precedence() {
        let cases = [
            (
                StandingReading {
                    waiting: ONE_APPROVAL,
                    working: true,
                    failed: true,
                    monitoring: true,
                    done: true,
                },
                Some(SessionStanding::NeedsIntervention(ONE_APPROVAL)),
            ),
            (
                StandingReading {
                    working: true,
                    failed: true,
                    monitoring: true,
                    done: true,
                    ..StandingReading::default()
                },
                Some(SessionStanding::Working),
            ),
            (
                StandingReading {
                    failed: true,
                    done: true,
                    ..StandingReading::default()
                },
                Some(SessionStanding::Failed),
            ),
            (
                StandingReading {
                    failed: true,
                    monitoring: true,
                    done: true,
                    ..StandingReading::default()
                },
                Some(SessionStanding::Failed),
            ),
            (
                StandingReading {
                    monitoring: true,
                    done: true,
                    ..StandingReading::default()
                },
                Some(SessionStanding::Monitoring),
            ),
            (
                StandingReading {
                    done: true,
                    ..StandingReading::default()
                },
                Some(SessionStanding::Done),
            ),
            (StandingReading::default(), None),
        ];

        for (reading, expected) in cases {
            assert_eq!(reading.standing(), expected);
        }
    }

    #[test]
    fn readings_alongside_each_other_present_the_highest_standing_of_either() {
        let working = StandingReading {
            working: true,
            ..StandingReading::default()
        };
        let needing = StandingReading {
            waiting: ONE_APPROVAL,
            ..StandingReading::default()
        };
        let done = StandingReading {
            done: true,
            ..StandingReading::default()
        };
        assert_eq!(
            done.alongside(needing).standing(),
            Some(SessionStanding::NeedsIntervention(ONE_APPROVAL))
        );
        assert_eq!(
            working.alongside(done).standing(),
            Some(SessionStanding::Working)
        );
        assert_eq!(
            StandingReading::default().alongside(done).standing(),
            Some(SessionStanding::Done)
        );
        assert_eq!(
            StandingReading::default()
                .alongside(StandingReading::default())
                .standing(),
            None
        );
    }

    #[test]
    fn a_viewed_reading_keeps_live_work_and_clears_outcomes() {
        let reading = StandingReading {
            failed: true,
            monitoring: true,
            done: true,
            ..StandingReading::default()
        };
        assert_eq!(
            reading.viewed().standing(),
            Some(SessionStanding::Monitoring)
        );
    }
}
