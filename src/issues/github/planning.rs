//! Best-effort planning statuses on `github.com`.
//!
//! Where GitHub offers an issue a workflow of its own beyond open and
//! closed, its planning statuses stand in for the standard four states. They
//! are asked in a GraphQL document of their own, so a host or an account
//! without them refuses only that document — never the reads it stands
//! beside — and the issue falls back to the standard states. A refusal is
//! remembered for a while for that host and token, so each detail read does
//! not ask again in vain. The query's shape is Shaman's best reading of a
//! preview GitHub has not settled; where GitHub answers otherwise, it is
//! read as a refusal.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde_json::Value;

use super::{Coordinates, GitHubIssues, parse};
use crate::{
    forge::{ForgeCredential, ForgeHost, Priority},
    protocol::{
        IssueErrorKind, IssueState, IssueStateCategory, IssueStateOption, SessionTimestamp,
    },
};

/// How long a refusal of planning statuses is remembered.
pub(super) const REJECTION_TTL: Duration = Duration::from_secs(10 * 60);

const PLANNING_QUERY: &str = "query IssuePlanningStatuses($owner: String!, $name: String!, $number: Int!) { \
     repository(owner: $owner, name: $name) { \
     planningStatuses { nodes { name category stateReason } } \
     issue(number: $number) { planningStatus { name } } } }";

/// Until when each `(host, token fingerprint)` is not asked for planning
/// statuses again.
pub(super) struct Rejections {
    ttl: Duration,
    until: Mutex<HashMap<(String, String), SessionTimestamp>>,
}

impl Rejections {
    pub(super) fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            until: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), SessionTimestamp>> {
        self.until
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn rejected(&self, key: &(String, String), now: SessionTimestamp) -> bool {
        self.lock().get(key).is_some_and(|until| *until > now)
    }

    fn reject(&self, key: (String, String), now: SessionTimestamp) {
        let ttl = u64::try_from(self.ttl.as_millis()).unwrap_or(u64::MAX);
        let mut until = self.lock();
        until.retain(|_, until| *until > now);
        until.insert(key, SessionTimestamp(now.0.saturating_add(ttl)));
    }
}

/// An issue's planning status and the workflow it moves through.
pub(super) struct Planning {
    pub(super) current: IssueState,
    pub(super) states: Vec<IssueStateOption>,
}

impl GitHubIssues {
    /// The planning statuses of the issue at `coordinates`, where its host is
    /// `github.com`, it offers them and has not refused them lately.
    pub(super) async fn planning(
        &self,
        coordinates: &Coordinates,
        credential: &ForgeCredential,
        priority: Priority,
    ) -> Option<Planning> {
        if coordinates.host != ForgeHost::github() {
            return None;
        }
        let key = (
            coordinates.host.as_str().to_owned(),
            credential.fingerprint().to_owned(),
        );
        if self.inner.planning.rejected(&key, self.inner.clock.now()) {
            return None;
        }
        let answer = self
            .graphql(
                &coordinates.host,
                PLANNING_QUERY,
                coordinates.variables(),
                priority,
                Some(credential),
            )
            .await;
        let data = match answer {
            Ok(data) => data,
            Err(error) => {
                // Only GitHub saying it has no such thing is remembered: a
                // rate limit or silence says nothing of planning statuses.
                if matches!(
                    error.kind,
                    IssueErrorKind::UnsupportedFeature
                        | IssueErrorKind::Forbidden
                        | IssueErrorKind::NotFound
                ) {
                    self.inner.planning.reject(key, self.inner.clock.now());
                }
                return None;
            }
        };
        // A repository offering none is as good as a refusal; one whose
        // issue stands in none of them is not.
        if parse::nodes(&data["repository"]["planningStatuses"]).is_empty() {
            self.inner.planning.reject(key, self.inner.clock.now());
        }
        read(&data)
    }
}

/// The planning statuses `data` answers, where it answers any.
fn read(data: &Value) -> Option<Planning> {
    let repository = &data["repository"];
    let current_name = repository["issue"]["planningStatus"]["name"].as_str();
    let mut states = parse::nodes(&repository["planningStatuses"])
        .iter()
        .filter_map(|node| {
            let name = node["name"].as_str()?.to_owned();
            let category = match node["category"].as_str()?.to_ascii_uppercase().as_str() {
                "OPEN" => IssueStateCategory::Open,
                "CLOSED" => IssueStateCategory::Closed,
                _ => IssueStateCategory::Unknown,
            };
            Some(IssueStateOption {
                current: Some(name.as_str()) == current_name,
                close_reason: node["stateReason"]
                    .as_str()
                    .map(str::to_ascii_lowercase)
                    .filter(|_| category == IssueStateCategory::Closed),
                name,
                category,
            })
        })
        .collect::<Vec<_>>();
    if states.is_empty() {
        return None;
    }
    let current = states.iter().find(|state| state.current)?;
    let current = IssueState {
        category: current.category,
        name: current.name.clone(),
        close_reason: current.close_reason.clone(),
    };
    states.dedup_by(|left, right| left.name == right.name);
    Some(Planning { current, states })
}
