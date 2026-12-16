//! One reading of open work for both read_subagent and a notice (ADR-0126).
use crate::protocol::{BrokeredProgress, SessionId, SessionTimestamp};
use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum SubagentProgress {
    Observed {
        elapsed_ms: u64,
        quiet_ms: u64,
        activity: Option<String>,
        command: Option<String>,
        command_duration_ms: Option<u64>,
        output: Option<String>,
        waiting: bool,
    },
    Unknown {
        unknown: bool,
        unreachable_ms: Option<u64>,
    },
}

impl SubagentProgress {
    pub(crate) fn at(
        now: SessionTimestamp,
        progress: Option<Box<BrokeredProgress>>,
        unreachable_since: Option<SessionTimestamp>,
    ) -> Self {
        let elapsed = |since: SessionTimestamp| now.0.saturating_sub(since.0);
        if unreachable_since.is_none()
            && let Some(p) = progress
        {
            return Self::Observed {
                elapsed_ms: elapsed(p.started_at),
                quiet_ms: elapsed(p.last_output_at.unwrap_or(p.started_at)),
                activity: p.activity,
                command: p.command,
                command_duration_ms: p.command_started_at.map(elapsed),
                output: p.output,
                waiting: p.waiting,
            };
        }
        Self::Unknown {
            unknown: true,
            unreachable_ms: unreachable_since.map(elapsed),
        }
    }
}

/// A quiet turn is still open. The delegating agent decides whether to act.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubagentInactivityNotice {
    pub subagent: SessionId,
    pub(crate) name: String,
    pub(crate) origin: Option<String>,
    pub(crate) progress: SubagentProgress,
}

impl fmt::Display for SubagentInactivityNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Subagent inactivity notice for {} ({})",
            self.name, self.subagent
        )?;
        if let Some(remote) = &self.origin {
            write!(f, " on {remote}")?;
        }
        match &self.progress {
            SubagentProgress::Unknown { unreachable_ms, .. } => {
                if let Some(ms) = unreachable_ms {
                    write!(f, ". Remote unreachable for {}s", ms / 1000)?;
                } else {
                    write!(f, ". The remote cannot report recent activity")?;
                }
                write!(f, ". Progress is unknown.")?;
            }
            SubagentProgress::Observed {
                elapsed_ms,
                quiet_ms,
                activity,
                command,
                command_duration_ms,
                output,
                ..
            } => {
                write!(
                    f,
                    ". Running for {}s. No output for {}s.",
                    elapsed_ms / 1000,
                    quiet_ms / 1000
                )?;
                if let Some(activity) = activity {
                    write!(f, " {activity}")?;
                }
                if let Some(ms) = command_duration_ms {
                    write!(f, " for {}s", ms / 1000)?;
                }
                if let Some(command) = command {
                    write!(f, "\nCommand: {command}")?;
                }
                if let Some(output) = output {
                    write!(f, "\nLast output: {output}")?;
                }
            }
        }
        f.write_str("\nWork remains open. Investigate with read_subagent. You can steer, stop or allow more time.")
    }
}
