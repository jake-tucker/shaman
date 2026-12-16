//! Supervision of brokered work (ADR-0126). The delegating server owns the
//! countdown even when a peer supplies the evidence. No timer survives a
//! server stop, and a due notice is rebuilt when its recipient can take it.
use super::{SessionRecord, SessionStore, SessionStoreState, brokered::latest_agent_message};
use crate::{
    protocol::{
        Activity, ActivityId, ActivityStatus, BrokeredProgress, SessionChange, SessionId,
        SessionSnapshot, SessionTimestamp, TranscriptItem, TurnId, TurnStatus,
    },
    provider::Report,
    redaction::shown,
};
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Default)]
pub(super) struct Supervision {
    active: HashSet<SessionId>,
    default: Option<u64>,
    clocks: HashMap<(SessionId, SessionId), Countdown>,
    overrides: HashMap<(SessionId, SessionId), u64>,
    commands: HashMap<(SessionId, ActivityId), SessionTimestamp>,
    checks: HashMap<SessionId, TurnId>,
}

impl Supervision {
    pub(super) fn forget(&mut self, deleted: &[SessionId]) {
        self.active.retain(|id| !deleted.contains(id));
        self.overrides
            .retain(|(caller, child), _| !deleted.contains(caller) && !deleted.contains(child));
        self.clocks
            .retain(|(caller, child), _| !deleted.contains(caller) && !deleted.contains(child));
        self.commands
            .retain(|(child, _), _| !deleted.contains(child));
        self.checks.retain(|caller, _| !deleted.contains(caller));
    }
}

#[derive(Default)]
struct Countdown {
    interval: Option<u64>,
    evidence: Option<(Option<TurnId>, SessionTimestamp)>,
    since: Option<SessionTimestamp>,
    last_notice: Option<SessionTimestamp>,
    pending: bool,
    paused: bool,
}

pub(super) struct Observation<'a> {
    pub recipient: SessionId,
    pub child: SessionId,
    pub turn: Option<TurnId>,
    pub evidence: SessionTimestamp,
    pub waiting: bool,
    pub unreachable: Option<SessionTimestamp>,
    pub remote: Option<&'a str>,
    pub progress: Option<&'a BrokeredProgress>,
}

pub(crate) struct SupervisionReading {
    pub interval: Option<u64>,
    pub progress: Option<Box<BrokeredProgress>>,
    pub unreachable_since: Option<SessionTimestamp>,
}

fn elapsed(now: SessionTimestamp, then: SessionTimestamp) -> u64 {
    now.0.saturating_sub(then.0)
}

impl Countdown {
    fn observe(
        &mut self,
        observation: &Observation<'_>,
        interval: Option<u64>,
        now: SessionTimestamp,
    ) {
        let evidence = (observation.turn, observation.evidence);
        if self.evidence != Some(evidence) {
            self.evidence = Some(evidence);
            self.pending = false;
            self.last_notice = None;
        }
        if self.paused || observation.waiting || self.interval != interval {
            if self.interval.is_some() || self.paused {
                self.since = Some(now);
            }
            self.last_notice = None;
            self.pending = false;
        }
        self.paused = observation.waiting;
        self.interval = interval;
    }

    fn due(&self, now: SessionTimestamp, second: Duration) -> bool {
        let (Some(interval), Some((_, evidence))) = (self.interval, self.evidence) else {
            return false;
        };
        let start = self
            .last_notice
            .into_iter()
            .chain(self.since)
            .fold(evidence, SessionTimestamp::max);
        !self.paused
            && !self.pending
            && u128::from(elapsed(now, start)) >= second.as_millis().saturating_mul(interval.into())
    }
}

impl SessionRecord {
    fn waiting_for_input(&self) -> bool {
        let inputs = &self.summary.standing_inputs;
        !inputs.pending_approvals.is_empty()
            || !inputs.pending_questionnaires.is_empty()
            || !inputs.submitting_approvals.is_empty()
            || !inputs.submitting_questionnaires.is_empty()
            || self.snapshot.only_waiting_on_subagents()
    }
}

fn excerpt(text: &str) -> String {
    let safe = shown(text);
    let from = safe.char_indices().rev().nth(499).map_or(0, |(i, _)| i);
    safe[from..].to_owned()
}

/// A command may have finished just before the provider stopped responding.
/// Prefer the most recent visible output, including that of a finished command.
fn latest_excerpt(snapshot: &SessionSnapshot, turn: TurnId) -> Option<String> {
    let message = latest_agent_message(snapshot, turn);
    let command = snapshot
        .activities
        .iter()
        .rev()
        .find_map(|activity| match activity {
            Activity::Command {
                id,
                turn_id,
                output,
                ..
            } if *turn_id == turn && !output.is_empty() => Some((*id, output)),
            _ => None,
        });
    match (message, command) {
        (Some(message), Some((id, output))) => {
            snapshot.transcript.iter().rev().find_map(|row| match row {
                TranscriptItem::Message { message_id } if *message_id == message.id => {
                    Some(excerpt(&message.content))
                }
                TranscriptItem::Activity { activity_id } if *activity_id == id => {
                    Some(excerpt(output))
                }
                _ => None,
            })
        }
        (Some(message), None) => Some(excerpt(&message.content)),
        (None, Some((_, output))) => Some(excerpt(output)),
        (None, None) => None,
    }
}

impl SessionStoreState {
    pub(super) fn observe_brokered_turn(
        &mut self,
        child: SessionId,
        changes: &[SessionChange],
        now: SessionTimestamp,
    ) {
        if !self.sessions[&child].is_brokered_subagent() {
            return;
        }
        let waiting = self.sessions[&child].waiting_for_input();
        if self.sessions[&child]
            .snapshot
            .turns
            .last()
            .is_some_and(|turn| turn.status == TurnStatus::Active)
        {
            self.supervision.active.insert(child);
            if waiting {
                self.pause_inactivity(child);
            }
        } else {
            self.supervision.active.remove(&child);
        }
        for change in changes {
            match change {
                SessionChange::ActivityAdded {
                    activity: Activity::Command { id, .. },
                } => {
                    self.supervision.commands.insert((child, *id), now);
                }
                SessionChange::TurnStatusChanged { status, .. } if status.is_terminal() => {
                    self.supervision.commands.retain(|(id, _), _| *id != child);
                }
                _ => {}
            }
        }
    }

    pub(super) fn pause_inactivity(&mut self, child: SessionId) {
        for ((_, target), clock) in &mut self.supervision.clocks {
            if *target == child {
                clock.paused = true;
                clock.pending = false;
            }
        }
    }

    pub(super) fn progress(&self, child: SessionId) -> Option<Box<BrokeredProgress>> {
        let record = self.sessions.get(&child)?;
        let snapshot = &record.snapshot;
        let turn = snapshot
            .turns
            .last()
            .filter(|turn| turn.status == TurnStatus::Active)?;
        let mut progress = BrokeredProgress {
            turn_id: turn.id,
            started_at: turn.started_at?,
            last_output_at: turn.last_output_at,
            waiting: record.waiting_for_input(),
            activity: None,
            command: None,
            command_started_at: None,
            output: latest_excerpt(snapshot, turn.id),
        };
        let activity = snapshot.activities.iter().rev().find(|a| {
            a.turn_id() == Some(turn.id)
                && a.status() == Some(ActivityStatus::Active)
                && !matches!(a, Activity::Reasoning { .. })
        });
        match activity {
            Some(Activity::Command { id, command, .. }) => {
                progress.activity = Some("Running a command".into());
                progress.command = Some(shown(command).chars().take(500).collect());
                progress.command_started_at = self.supervision.commands.get(&(child, *id)).copied();
            }
            Some(Activity::ToolCall { name, .. }) => {
                progress.activity = Some(shown(name).chars().take(500).collect())
            }
            Some(Activity::FileChange { .. }) => progress.activity = Some("Editing files".into()),
            _ => {}
        }
        Some(Box::new(progress))
    }
}

impl SessionStoreState {
    fn observations(&self) -> impl Iterator<Item = Observation<'_>> {
        let local = self
            .supervision
            .active
            .iter()
            .filter_map(move |child| {
                let record = self.sessions.get(child)?;
                let turn = record.snapshot.turns.last()?;
                Some(record.delegated_work.owed().iter().filter_map(move |work| {
                    if work.working_turn() != Some(turn.id)
                        || !self.sessions.contains_key(&work.recipient.0)
                    {
                        return None;
                    }
                    Some(Observation {
                        child: *child,
                        recipient: work.recipient.0,
                        turn: Some(turn.id),
                        evidence: turn.last_output_at.or(turn.started_at)?,
                        waiting: record.waiting_for_input(),
                        unreachable: None,
                        remote: None,
                        progress: None,
                    })
                }))
            })
            .flatten();
        local.chain(self.remote_subagents.observations())
    }

    fn interval(&self, caller: SessionId, child: SessionId) -> Option<u64> {
        self.supervision.default.map(|default| {
            self.supervision
                .overrides
                .get(&(caller, child))
                .copied()
                .unwrap_or(default)
        })
    }

    pub(super) fn set_interval(
        &mut self,
        caller: SessionId,
        child: SessionId,
        seconds: Option<u64>,
    ) {
        let key = (caller, child);
        self.supervision.overrides.remove(&key);
        if let Some(seconds) = seconds
            && self.supervision.default.is_some()
        {
            self.supervision.overrides.insert(key, seconds);
        }
        self.supervision.clocks.insert(
            key,
            Countdown {
                since: Some(SessionTimestamp::now()),
                ..Default::default()
            },
        );
    }

    fn check_inactivity(&mut self, default: Option<u64>, second: Duration) {
        let now = SessionTimestamp::now();
        if self.supervision.default != default {
            self.supervision.default = default;
            if default.is_none() {
                self.supervision.overrides.clear();
            }
            for (key, clock) in &mut self.supervision.clocks {
                if !self.supervision.overrides.contains_key(key) {
                    clock.since = Some(now);
                    clock.pending = false;
                }
            }
        }
        let mut previous = std::mem::take(&mut self.supervision.clocks);
        let mut clocks = HashMap::new();
        let mut wake = HashSet::new();
        for observation in self.observations() {
            let key = (observation.recipient, observation.child);
            let mut clock = previous.remove(&key).unwrap_or_default();
            clock.observe(&observation, self.interval(key.0, key.1), now);
            if clock.due(now, second) {
                clock.pending = true;
                if !self
                    .sessions
                    .get(&key.0)
                    .is_some_and(|record| record.notify_wait(key.1))
                {
                    wake.insert(key.0);
                }
            }
            clocks.insert(key, clock);
        }
        self.supervision.clocks = clocks;
        if let Some(tx) = &self.report_notices {
            for recipient in wake {
                let _ = tx.send(recipient);
            }
        }
    }

    fn notice(&self, observation: &Observation<'_>, now: SessionTimestamp) -> String {
        let child = observation.child;
        let name = self.subagent_name(observation.recipient, child);
        let origin = observation
            .remote
            .map(|remote| format!(" on {remote}"))
            .unwrap_or_default();
        let mut text = format!("Subagent inactivity notice for {name} ({child}){origin}. ");
        if let Some(lost) = observation.unreachable {
            text.push_str(&format!(
                "Remote unreachable for {}s. Progress is unknown.",
                elapsed(now, lost) / 1000
            ));
        } else if let Some(progress) = observation
            .progress
            .cloned()
            .map(Box::new)
            .or_else(|| self.progress(child))
        {
            text.push_str(&format!(
                "Running for {}s. No output for {}s.",
                elapsed(now, progress.started_at) / 1000,
                elapsed(now, observation.evidence) / 1000
            ));
            if let Some(activity) = progress.activity {
                text.push_str(&format!(" {activity}"));
            }
            if let Some(start) = progress.command_started_at {
                text.push_str(&format!(" for {}s", elapsed(now, start) / 1000));
            }
            if let Some(command) = progress.command {
                text.push_str(&format!("\nCommand: {command}"));
            }
            if let Some(output) = progress.output {
                text.push_str(&format!("\nLast output: {output}"));
            }
        } else {
            text.push_str("The remote cannot report recent activity. Progress is unknown.");
        }
        text.push_str("\nWork remains open. Investigate with read_subagent. You can steer, stop or allow more time.");
        text
    }

    /// Reconcile just before a steer, wake or tool answer. A pending flag
    /// represents every missed tick and carries no stale transcript data.
    pub(super) fn take_notices(
        &mut self,
        caller: SessionId,
        targets: Option<&[SessionId]>,
    ) -> Vec<Report> {
        if !self
            .supervision
            .clocks
            .iter()
            .any(|((recipient, _), c)| *recipient == caller && c.pending)
        {
            return Vec::new();
        }
        let mut reports = Vec::new();
        let now = SessionTimestamp::now();
        let mut clocks = std::mem::take(&mut self.supervision.clocks);
        for observation in self.observations().filter(|o| o.recipient == caller) {
            let child = observation.child;
            let Some(clock) = clocks.get_mut(&(caller, child)) else {
                continue;
            };
            if !clock.pending
                || targets.is_some_and(|ids| !ids.contains(&child))
                || (targets.is_none()
                    && self
                        .sessions
                        .get(&caller)
                        .is_some_and(|r| r.notify_wait(child)))
            {
                continue;
            }
            clock.observe(&observation, self.interval(caller, child), now);
            if clock.pending {
                reports.push(Report::SubagentInactivity {
                    subagent: child,
                    notice: self.notice(&observation, now),
                });
                clock.pending = false;
                clock.last_notice = Some(now);
            }
        }
        self.supervision.clocks = clocks;
        reports
    }

    pub(super) fn reroute_notices(&self, caller: SessionId) {
        if let Some(record) = self.sessions.get(&caller)
            && self
                .supervision
                .clocks
                .iter()
                .any(|((recipient, child), clock)| {
                    *recipient == caller && clock.pending && !record.notify_wait(*child)
                })
            && let Some(tx) = &self.report_notices
        {
            let _ = tx.send(caller);
        }
    }

    pub(super) fn retry_notice(&mut self, caller: SessionId, child: SessionId) {
        if let Some(clock) = self.supervision.clocks.get_mut(&(caller, child)) {
            clock.pending = true;
        }
    }

    pub(super) fn notice_input(&mut self, caller: SessionId, reports: &[Report]) {
        if reports
            .iter()
            .any(|r| !matches!(r, Report::SubagentInactivity { .. }))
        {
            self.supervision.checks.remove(&caller);
        }
    }

    pub(super) fn begin_check(&mut self, caller: SessionId, turn: TurnId, reports: &[Report]) {
        if reports
            .iter()
            .all(|report| matches!(report, Report::SubagentInactivity { .. }))
        {
            self.supervision.checks.insert(caller, turn);
        }
    }

    pub(super) fn checking(&self, caller: SessionId, turn: TurnId) -> bool {
        self.supervision.checks.get(&caller) == Some(&turn)
    }
}

impl SessionStore {
    pub(crate) fn start_supervision(&self, second: Duration, mut shutdown: watch::Receiver<bool>) {
        let mut settings = self.settings_changes();
        let second = second.max(Duration::from_millis(1));
        let state = self.state.clone();
        let check = move |settings: &mut watch::Receiver<crate::protocol::SettingsSnapshot>| {
            let default = settings
                .borrow_and_update()
                .settings
                .broker
                .subagent_inactivity_timeout
                .seconds();
            state
                .lock()
                .expect("Session store lock is not poisoned")
                .check_inactivity(default, second);
        };
        // Accept overrides even if a spawn arrives before the first tick.
        check(&mut settings);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + second, second);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = crate::provider::wait_for_shutdown(&mut shutdown) => break,
                    _ = ticks.tick() => {},
                    changed = settings.changed() => if changed.is_err() {break},
                }
                check(&mut settings);
            }
        });
    }

    pub(crate) fn notice_waiting(&self, caller: SessionId) -> bool {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .supervision
            .clocks
            .iter()
            .any(|((recipient, _), clock)| *recipient == caller && clock.pending)
    }

    pub(crate) fn wait_notices(&self, caller: SessionId, targets: &[SessionId]) -> Vec<String> {
        self.state
            .lock()
            .expect("Session store lock is not poisoned")
            .take_notices(caller, Some(targets))
            .into_iter()
            .map(|r| r.to_string())
            .collect()
    }
}

impl SessionStore {
    pub(crate) fn configure_interval(
        &self,
        caller: SessionId,
        child: SessionId,
        seconds: Option<u64>,
    ) {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        state.set_interval(caller, child, seconds);
    }

    pub(crate) fn adjust_interval(
        &self,
        caller: SessionId,
        child: SessionId,
        seconds: u64,
    ) -> bool {
        let mut state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        if state.supervision.default.is_none()
            || !state
                .observations()
                .any(|o| o.child == child && o.recipient == caller)
        {
            return false;
        }
        state.set_interval(caller, child, Some(seconds));
        true
    }

    pub(crate) fn supervision_reading(
        &self,
        caller: SessionId,
        child: SessionId,
    ) -> SupervisionReading {
        let state = self
            .state
            .lock()
            .expect("Session store lock is not poisoned");
        SupervisionReading {
            interval: state.interval(caller, child),
            unreachable_since: state.remote_subagents.unreachable_since(child),
            progress: state.progress(child).or_else(|| {
                state
                    .remote_subagents
                    .progress(child)
                    .cloned()
                    .map(Box::new)
            }),
        }
    }
}
