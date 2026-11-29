//! What the Working Indicator of an open Session says: which kind of work is
//! under way, when it began, what a Monitoring Session waits on and the Model
//! working, each in the words every Client says them in. Where it stands, how
//! its label shimmers and what it offers to stop the work are each Client's.

use shaman_protocol::{
    ModelAttribution, ModelId, ProviderId, SessionSnapshot, SessionStatus, SessionTimestamp,
    TurnStatus, WatchSummary,
};

/// Which kind of work a Working Indicator stands for.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum WorkingState {
    CreatingWorktree,
    Working,
    /// Working spent on Subagents rather than the Agent's own work: its Turn
    /// has settled with Subagents still working, or the Turn's only work is
    /// the Agent waiting on them through the Broker.
    WaitingForSubagents,
    /// Nothing is Working, but Watches the Agent left running may still wake
    /// it (ADR 0030). Interrupting stops them rather than any Turn.
    Monitoring,
    /// Nothing reads as at work, but a pending Move waits on what its Provider
    /// owes the Agent (ADR 0059). Interrupting gives up waiting.
    WaitingToMove,
    /// This Client asked the Session's Server to Move it and has not heard
    /// back: a Worktree being made, or the Agent resuming where it now works.
    /// Nothing is offered to interrupt, since the ask is already the Server's.
    Moving,
}

impl WorkingState {
    /// What the indicator says first.
    pub const fn label(self) -> &'static str {
        match self {
            Self::CreatingWorktree => "Creating worktree",
            Self::Working => "Working",
            Self::WaitingForSubagents => "Waiting for subagents",
            Self::Monitoring => "Monitoring",
            Self::WaitingToMove => "Waiting to move",
            Self::Moving => "Moving session",
        }
    }
}

/// What an open Session's Working Indicator says, read from the Session as
/// its Server last said it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkingIndicator {
    pub state: WorkingState,
    /// When the time it counts began: when Working began, or, Monitoring,
    /// when Monitoring did. None where it counts no time.
    pub since: Option<SessionTimestamp>,
    /// What a Monitoring Session waits on, already worded.
    pub watching: Option<String>,
    /// The Model its Provider last saw working in the Turn under way, while
    /// the indicator says Working: what the TUI names.
    pub executing: Option<ModelAttribution>,
    /// The Model the Turn under way began with, its Agent Selection's then,
    /// while the indicator says Working: what a change of the Agent Selection
    /// while it works leaves standing.
    pub began_with: Option<(ProviderId, ModelId)>,
}

impl WorkingIndicator {
    /// What `snapshot`'s Working Indicator says, where it has one: Working,
    /// or waiting on Subagents, while its Session works; Monitoring while
    /// only its Watches are left; while `moving`, as this Client has asked
    /// its Server to Move it and heard nothing back, Moving; and while a Move
    /// it asked for waits on the work under way, Waiting to move.
    pub fn of(snapshot: &SessionSnapshot, moving: bool) -> Option<Self> {
        let (state, since) = if let Some(since) = snapshot.working_since() {
            // Working is waiting on Subagents once the Turn has settled with
            // them still at work, and while the Turn's only work is its
            // Agent's wait on them.
            let state = if snapshot.session.status == SessionStatus::Active
                && !snapshot.only_waiting_on_subagents()
            {
                WorkingState::Working
            } else {
                WorkingState::WaitingForSubagents
            };
            (state, Some(since))
        } else if let Some(since) = snapshot.monitoring_since() {
            (WorkingState::Monitoring, Some(since))
        } else if moving {
            (WorkingState::Moving, None)
        } else if snapshot.session.pending_move.is_some() {
            (WorkingState::WaitingToMove, None)
        } else {
            return None;
        };
        let working = state == WorkingState::Working;
        let active = |turn_id| {
            snapshot
                .turns
                .iter()
                .any(|turn| turn.id == turn_id && turn.status == TurnStatus::Active)
        };
        let executing = snapshot
            .current_model
            .as_ref()
            .filter(|current| working && active(current.turn_id))
            .map(|current| current.model.clone());
        let began_with = working
            .then(|| {
                snapshot
                    .turns
                    .iter()
                    .rev()
                    .find(|turn| turn.status == TurnStatus::Active)
            })
            .flatten()
            .and_then(|turn| turn.agent.as_ref())
            .map(|agent| {
                (
                    agent.selection.provider.clone(),
                    agent.selection.model.clone(),
                )
            });
        Some(Self {
            state,
            since,
            watching: (state == WorkingState::Monitoring)
                .then(|| watching_subject(&snapshot.watches))
                .flatten(),
            executing,
            began_with,
        })
    }

    /// The Model a Client that has no catalog of names names working: the
    /// one its Provider says works, else the one the Turn began with, by its
    /// id ([`model_named`]).
    pub fn model_named(&self) -> Option<&str> {
        self.executing
            .as_ref()
            .map(|model| &model.actual)
            .or(self.began_with.as_ref().map(|(_, model)| model))
            .map(model_named)
    }
}

/// How a Model is named where no catalog names it: by its id, but for the
/// one every Provider routes for itself.
pub fn model_named(model: &ModelId) -> &str {
    match model.as_str() {
        "auto" => "Auto",
        id => id,
    }
}

/// How the Working Indicator names what a Monitoring Session waits on: its one
/// Watch by the description its Provider gave it, or several by how many there
/// are, so the line stays one line however many there are.
pub fn watching_subject(watches: &[WatchSummary]) -> Option<String> {
    match watches {
        [] => None,
        [watch] => Some(watch.description.clone()),
        several => Some(format!("{} watches", several.len())),
    }
}

/// How long the work has been under way, from `since` to `now`, as Codex puts
/// it: seconds, then minutes with their seconds zero-padded, then hours with
/// both.
pub fn working_elapsed(since: SessionTimestamp, now: SessionTimestamp) -> String {
    let seconds = now.0.saturating_sub(since.0) / 1_000;
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{minutes}m {:02}s", seconds % 60);
    }
    format!(
        "{}h {:02}m {:02}s",
        minutes / 60,
        minutes % 60,
        seconds % 60
    )
}

/// How long until what [`working_elapsed`] says from `since` next moves, at
/// `now`, in milliseconds: the rest of the second under way.
pub fn until_elapsed_moves(since: SessionTimestamp, now: SessionTimestamp) -> u64 {
    1_000 - now.0.saturating_sub(since.0) % 1_000
}

#[cfg(test)]
mod tests {
    use shaman_protocol::{AgentId, AgentIdentity, AgentSelection, WorkingModel};

    use super::*;
    use crate::fixtures;

    #[test]
    fn working_names_the_model_its_provider_says_works_else_the_one_its_turn_began_with() {
        let mut snapshot = fixtures::snapshot();
        assert_eq!(WorkingIndicator::of(&snapshot, false), None, "at rest");
        let mut turn = fixtures::turn(None, TurnStatus::Active);
        turn.agent = Some(AgentIdentity {
            agent: AgentId::new("agent"),
            selection: AgentSelection {
                provider: ProviderId::new("claude"),
                model: ModelId::new("claude-fable-5-2"),
                options: Vec::new(),
            },
        });
        let turn_id = turn.id;
        snapshot.turns.push(turn);
        snapshot.session.status = SessionStatus::Active;
        snapshot.session.working_since = Some(SessionTimestamp(5_000));
        let working = WorkingIndicator::of(&snapshot, false).expect("working");
        assert_eq!(working.state, WorkingState::Working);
        assert_eq!(working.since, Some(SessionTimestamp(5_000)));
        assert_eq!(working.model_named(), Some("claude-fable-5-2"));

        snapshot.current_model = Some(WorkingModel {
            turn_id,
            model: ModelAttribution {
                provider: ProviderId::new("claude"),
                selected: ModelId::new("claude-fable-5-2"),
                actual: ModelId::new("claude-opus-5-5"),
            },
        });
        let evidenced = WorkingIndicator::of(&snapshot, false).expect("working");
        assert_eq!(evidenced.model_named(), Some("claude-opus-5-5"));

        // Settled, a Move this Client asked for and has not heard back of says so, naming no Model.
        snapshot.session.status = SessionStatus::Idle;
        snapshot.session.working_since = None;
        snapshot.turns[0].status = TurnStatus::Completed;
        let moving = WorkingIndicator::of(&snapshot, true).expect("moving");
        assert_eq!(
            (moving.state.label(), moving.since, moving.model_named()),
            ("Moving session", None, None)
        );
    }

    #[test]
    fn elapsed_time_reads_as_codex_reads_it() {
        let at = |ms: u64| working_elapsed(SessionTimestamp(1_000), SessionTimestamp(1_000 + ms));
        assert_eq!(at(12_999), "12s");
        assert_eq!(at(61_000), "1m 01s");
        assert_eq!(at(3_723_000), "1h 02m 03s");
        assert_eq!(
            until_elapsed_moves(SessionTimestamp(1_000), SessionTimestamp(13_250)),
            750
        );
    }

    #[test]
    fn a_model_no_catalog_names_is_named_by_its_id() {
        assert_eq!(model_named(&ModelId::new("auto")), "Auto");
        assert_eq!(
            model_named(&ModelId::new("claude-fable-5-2")),
            "claude-fable-5-2"
        );
    }
}
