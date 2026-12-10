//! What the Working Indicator of an open Session says: which kind of work is
//! under way, when it began, what a Monitoring Session waits on and the Model
//! working, each in the words every Client says them in. Where it stands, how
//! its label shimmers and what it offers to stop the work are each Client's.

use std::borrow::Cow;

use shaman_protocol::{
    Activity, ModelId, ProviderId, SessionSnapshot, SessionStatus, SessionTimestamp, TurnStatus,
    WatchSummary,
};

use crate::submission::{ClaimState, ProvisionalSession, ProvisionalSessionPhase};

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
    /// when Monitoring did. None where it counts no time — including while
    /// stilled because its Remote stopped answering.
    pub since: Option<SessionTimestamp>,
    /// What a Monitoring Session waits on, already worded.
    pub watching: Option<String>,
    /// The Model it names working in the Turn under way, while it says
    /// Working, with the Provider whose it is: see [`Self::of`].
    pub model: Option<(ProviderId, ModelId)>,
    /// The Unreachable Remote whose silence has stilled this indicator, if
    /// any. While stilled, elapsed time stops counting, [`Self::label`] reads
    /// e.g. `"Working when <remote> last answered"`, and no interrupt is
    /// offered.
    pub stilled_remote: Option<String>,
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
        let model = (state == WorkingState::Working)
            .then(|| working_model(snapshot))
            .flatten();
        Some(Self {
            state,
            since,
            watching: (state == WorkingState::Monitoring)
                .then(|| watching_subject(&snapshot.watches))
                .flatten(),
            model,
            stilled_remote: None,
        })
    }

    /// What a Provisional Session's Working Indicator says while its claim is
    /// on its way: Creating worktree while a Worktree is being made, and
    /// Working while the Server is being asked for the Session. None once
    /// refused (a refusal stands in its place), and with no elapsed time,
    /// since only the Server knows when Working began.
    pub fn provisional(claim: &ProvisionalSession) -> Option<Self> {
        let ClaimState::Claimed { .. } = claim.state() else {
            return None;
        };
        let state = match claim.phase() {
            ProvisionalSessionPhase::PreparingWorktree => WorkingState::CreatingWorktree,
            ProvisionalSessionPhase::CreatingSession => WorkingState::Working,
        };
        Some(Self {
            state,
            since: None,
            watching: None,
            model: None,
            stilled_remote: None,
        })
    }

    /// Stills this indicator because its Session's Remote `remote` has
    /// stopped answering: elapsed time stops counting and the label says the
    /// work was in progress when `remote` last answered.
    pub fn still(mut self, remote: impl Into<String>) -> Self {
        self.since = None;
        self.stilled_remote = Some(remote.into());
        self
    }

    /// Whether this indicator is stilled because its Session's Remote is
    /// Unreachable.
    pub fn is_stilled(&self) -> bool {
        self.stilled_remote.is_some()
    }

    /// What the indicator says first: its state's label while live, or
    /// `"<label> when <remote> last answered"` (with any Monitoring subject
    /// woven before `"when <remote> last answered"`) while stilled.
    pub fn label(&self) -> Cow<'static, str> {
        match &self.stilled_remote {
            None => Cow::Borrowed(self.state.label()),
            Some(remote) => Cow::Owned(stilled_label(self.state, self.watching.as_deref(), remote)),
        }
    }

    /// The Model it names working.
    pub fn working_model(&self) -> Option<&ModelId> {
        self.model.as_ref().map(|(_, model)| model)
    }
}

/// What a stilled Working Indicator says first when its Remote `remote` has
/// stopped answering, weaving `watching` (for a Monitoring Session) before
/// `"when <remote> last answered"`.
pub fn stilled_label(state: WorkingState, watching: Option<&str>, remote: &str) -> String {
    match watching {
        Some(watching) => format!("{} {watching} when {remote} last answered", state.label()),
        None => format!("{} when {remote} last answered", state.label()),
    }
}

/// The Model working in `snapshot`'s Turn under way, as the Working Indicator
/// names it: the one its Provider's evidence names, beneath any routing of the
/// Agent Selection, while it names one; none where the Turn has evidence of
/// its Model Calls and nothing names the Model working now, since an absent
/// Model asserts nothing; and where its Provider gives no evidence at all, the
/// Model the Turn's own Agent Selection gave it as it began. Never the
/// Session's Agent Selection, which may have changed while the Turn works.
fn working_model(snapshot: &SessionSnapshot) -> Option<(ProviderId, ModelId)> {
    let turn = snapshot
        .turns
        .iter()
        .rev()
        .find(|turn| turn.status == TurnStatus::Active)?;
    if let Some(current) = snapshot
        .current_model
        .as_ref()
        .filter(|current| current.turn_id == turn.id)
    {
        return Some((current.model.provider.clone(), current.model.actual.clone()));
    }
    let evidenced = snapshot.activities.iter().any(
        |activity| matches!(activity, Activity::ModelCalls { turn_id, .. } if *turn_id == turn.id),
    );
    if evidenced {
        return None;
    }
    let selection = &turn.agent.as_ref()?.selection;
    Some((selection.provider.clone(), selection.model.clone()))
}

/// How a Model is named where no catalog names it: by its id, but for the
/// one every Provider routes for itself. The desktop app names every Model so
/// until it reads the catalog, which comes with its Model Picker.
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
        [watch] => {
            let description = watch
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (!description.is_empty()).then_some(description)
        }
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
    use shaman_protocol::{AgentId, AgentIdentity, AgentSelection, ModelAttribution, WorkingModel};

    use super::*;
    use crate::fixtures;

    #[test]
    fn working_names_the_evidenced_model_else_none_if_uncertain_else_the_turns_own() {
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
        let named = |snapshot: &SessionSnapshot| {
            WorkingIndicator::of(snapshot, false)
                .expect("working")
                .working_model()
                .map(ModelId::as_str)
                .map(str::to_owned)
        };

        // A Provider that gives no evidence of the Model working, as Claude's and Codex's do not: the Model the
        // Turn's own Agent Selection gave it as it began.
        let working = WorkingIndicator::of(&snapshot, false).expect("working");
        assert_eq!(working.state, WorkingState::Working);
        assert_eq!(working.since, Some(SessionTimestamp(5_000)));
        assert_eq!(named(&snapshot).as_deref(), Some("claude-fable-5-2"));
        // The Session's Agent Selection changed while the Turn works moves nothing it names.
        snapshot.session.agent_selection = Some(AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("claude-haiku-5-5"),
            options: Vec::new(),
        });
        assert_eq!(named(&snapshot).as_deref(), Some("claude-fable-5-2"));

        // Evidence of the Model working: the one it names.
        let attribution = ModelAttribution {
            provider: ProviderId::new("claude"),
            selected: ModelId::new("claude-fable-5-2"),
            actual: ModelId::new("claude-opus-5-5"),
        };
        snapshot.current_model = Some(WorkingModel {
            turn_id,
            model: attribution.clone(),
        });
        snapshot.activities.push(Activity::ModelCalls {
            id: shaman_protocol::ActivityId::new(),
            turn_id,
            calls: vec![attribution],
        });
        assert_eq!(named(&snapshot).as_deref(), Some("claude-opus-5-5"));

        // Evidence that leaves the Model working uncertain: none, since an absent Model asserts nothing.
        snapshot.current_model = None;
        assert_eq!(named(&snapshot), None);

        // Settled, a Move this Client asked for and has not heard back of says so, naming no Model.
        snapshot.session.status = SessionStatus::Idle;
        snapshot.session.working_since = None;
        snapshot.turns[0].status = TurnStatus::Completed;
        let moving = WorkingIndicator::of(&snapshot, true).expect("moving");
        assert_eq!(
            (moving.state.label(), moving.since, moving.working_model()),
            ("Moving session", None, None)
        );
    }

    #[test]
    fn a_provisional_session_says_creating_worktree_or_working_with_no_elapsed_time() {
        let mut model = fixtures::model();
        fixtures::write(&mut model, "begin here");
        let applied = fixtures::submit(&mut model, shaman_protocol::PromptDelivery::Steer);
        let (attempt, prompt_id) = match applied.transition {
            crate::entrance::ClientTransition::CreateSession { attempt, request } => {
                (attempt, request.prompt.id)
            }
            other => panic!("expected a creation, got {other:?}"),
        };
        let working = model.working_indicator().expect("provisional indicator");
        assert_eq!(working.state, WorkingState::Working);
        assert_eq!(working.state.label(), "Working");
        assert_eq!(working.since, None);
        assert_eq!(working.working_model(), None);

        // Once refused, no indicator stands.
        fixtures::apply(
            &mut model,
            crate::entrance::ClientEvent::SessionCreationFailed {
                attempt,
                prompt_id,
                code: None,
                error: "no room".to_owned(),
            },
        );
        assert_eq!(model.working_indicator(), None);

        // While a Worktree is being prepared for the claim, it says Creating worktree.
        let mut preparing = fixtures::model();
        fixtures::write(&mut preparing, "begin in worktree");
        let landing = crate::submission::LandingPlace {
            new_worktree: Some(fixtures::intent()),
            ..fixtures::landing()
        };
        fixtures::act(
            &mut preparing,
            crate::entrance::ReaderAct::Submit {
                delivery: shaman_protocol::PromptDelivery::Steer,
                landing,
            },
        );
        let creating = preparing
            .working_indicator()
            .expect("creating worktree indicator");
        assert_eq!(creating.state, WorkingState::CreatingWorktree);
        assert_eq!(creating.state.label(), "Creating worktree");
        assert_eq!(creating.since, None);

        // Waiting on Subagents: a settled Session still working on them says so with no Model.
        let mut subagents = fixtures::snapshot();
        subagents.session.status = SessionStatus::Idle;
        subagents.session.working_since = Some(SessionTimestamp(5_000));
        let waiting = WorkingIndicator::of(&subagents, false).expect("waiting for subagents");
        assert_eq!(waiting.state, WorkingState::WaitingForSubagents);
        assert_eq!(waiting.state.label(), "Waiting for subagents");
        assert_eq!(waiting.since, Some(SessionTimestamp(5_000)));
        assert_eq!(waiting.working_model(), None);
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

    #[test]
    fn a_stilled_monitoring_indicator_weaves_its_watches_before_the_remote_clause() {
        let mut snapshot = fixtures::snapshot();
        snapshot.session.monitoring_since = Some(SessionTimestamp(5_000));
        snapshot.watches = (1..=3)
            .map(|index| WatchSummary {
                description: format!("watch {index}"),
                started_at: SessionTimestamp(5_000),
                kind: shaman_protocol::WatchKind::Provider,
            })
            .collect();
        let stilled = WorkingIndicator::of(&snapshot, false)
            .expect("monitoring")
            .still("studio");
        assert_eq!(stilled.since, None);
        assert_eq!(
            stilled.label(),
            "Monitoring 3 watches when studio last answered"
        );
    }

    #[test]
    fn watching_subject_collapses_a_multiline_watch_description_onto_one_line() {
        let watches = [WatchSummary {
            description: "python3 - <<'EOF'\n  print(1)\nEOF".to_owned(),
            started_at: SessionTimestamp(5_000),
            kind: shaman_protocol::WatchKind::Provider,
        }];
        assert_eq!(
            watching_subject(&watches).as_deref(),
            Some("python3 - <<'EOF' print(1) EOF")
        );
    }
}
