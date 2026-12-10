//! Planning statuses: the workflow of its own a `github.com` repository may
//! give its issues, beyond open and closed.
//!
//! GitHub offers them as a preview, to the accounts it has enrolled, and no
//! GitHub Enterprise Server has them at all. A host or an account without
//! them refuses any document naming them whole, so they are only ever asked
//! in a document of their own, never in a read another depends on: refused,
//! the issue stands in the standard states ([`parse::standard_states`]), and
//! the refusal is remembered for that host and token for a while, so each
//! read does not ask again in vain. A repository that merely has none
//! answers null, which says nothing of the next repository and so is never
//! remembered. An issue is moved to a planning status by a mutation naming
//! the status by its id.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde_json::{Value, json};

use super::{Coordinates, GitHubIssues, parse};
use crate::{
    forge::{ForgeCredential, ForgeHost, Priority},
    issues::IssueError,
    protocol::{
        IssueErrorKind, IssueState, IssueStateCategory, IssueStateOption, SessionTimestamp,
    },
};

/// How long a refusal of planning statuses is remembered.
pub(super) const REJECTION_TTL: Duration = Duration::from_secs(10 * 60);

/// A planning status's fields, in a GraphQL selection.
pub(super) const STATUS_FIELDS: &str =
    "... on PlanningStatus { id name category { key state stateReason } }";

const SET_STATUS: &str = "mutation SetIssueStatus($issue: ID!, $status: ID!) { \
     setIssueStatus(input: { issueId: $issue, statusId: $status }) { clientMutationId } }";

fn planning_query() -> String {
    format!(
        "query IssuePlanningStatuses($owner: String!, $name: String!, $number: Int!) {{ \
         repository(owner: $owner, name: $name) {{ \
         planningStatuses(first: 50) {{ nodes {{ {STATUS_FIELDS} }} }} \
         issue(number: $number) {{ viewerCanSetStatus status {{ {STATUS_FIELDS} }} }} }} }}"
    )
}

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

/// One of a repository's planning statuses.
#[derive(Clone, Debug)]
pub(super) struct PlanningStatus {
    /// What a move to it names it by.
    pub(super) id: String,
    /// Its category's stable key: `planned`, `started`, `duplicate`.
    key: String,
    pub(super) state: IssueState,
}

impl PlanningStatus {
    fn read(node: &Value) -> Option<Self> {
        let category = &node["category"];
        Some(Self {
            id: node["id"].as_str()?.to_owned(),
            key: parse::text(&category["key"]),
            state: status_state(node)?,
        })
    }

    /// Whether an issue is moved to it by naming it. Closing one as a
    /// duplicate that way would need the issue it duplicates, which nothing
    /// here names, so GitHub is left to find the status of one closed so.
    pub(super) fn is_set_by_id(&self) -> bool {
        self.key != "duplicate"
    }
}

/// How an issue in the planning status `node` stands.
pub(super) fn status_state(node: &Value) -> Option<IssueState> {
    let category = &node["category"];
    let closed = category["state"].as_str()? == "CLOSED";
    Some(IssueState {
        name: node["name"].as_str()?.to_owned(),
        category: if closed {
            IssueStateCategory::Closed
        } else {
            IssueStateCategory::Open
        },
        close_reason: parse::optional_text(&category["stateReason"])
            .filter(|_| closed)
            .map(|reason| reason.to_ascii_lowercase()),
    })
}

/// An issue's planning status, and those it may be moved to.
#[derive(Clone, Debug)]
pub(super) struct Planning {
    pub(super) current: IssueState,
    pub(super) statuses: Vec<PlanningStatus>,
    pub(super) settable: bool,
}

impl Planning {
    /// Its statuses as an issue's detail offers them, in display order.
    pub(super) fn states(&self) -> Vec<IssueStateOption> {
        self.statuses
            .iter()
            .map(|status| IssueStateOption {
                current: status.state == self.current,
                name: status.state.name.clone(),
                category: status.state.category,
                close_reason: status.state.close_reason.clone(),
            })
            .collect()
    }

    fn read(data: &Value) -> Option<Self> {
        let repository = &data["repository"];
        let issue = &repository["issue"];
        let statuses = parse::nodes(&repository["planningStatuses"])
            .iter()
            .filter_map(PlanningStatus::read)
            .collect::<Vec<_>>();
        Some(Self {
            current: status_state(&issue["status"])?,
            settable: issue["viewerCanSetStatus"].as_bool().unwrap_or(false),
            statuses: (!statuses.is_empty()).then_some(statuses)?,
        })
    }
}

/// Whether `error` is GitHub refusing the document for naming planning
/// statuses, rather than failing to answer it: a rate limit, silence or an
/// organisation's single sign-on says nothing of them.
fn refuses_planning(error: &IssueError) -> bool {
    error.kind == IssueErrorKind::UnsupportedFeature
        || (error.kind == IssueErrorKind::UpstreamUnavailable
            && [
                "planningStatus",
                "PlanningStatus",
                "viewerCanSetStatus",
                "'status'",
            ]
            .iter()
            .any(|named| error.message.contains(named)))
}

impl GitHubIssues {
    /// What a refusal of `credential`'s on `host` is remembered by, where
    /// planning statuses may be asked of it now: never but on `github.com`,
    /// nor while it is remembered to have refused them.
    fn planning_key(
        &self,
        host: &ForgeHost,
        credential: &ForgeCredential,
    ) -> Option<(String, String)> {
        let key = (
            host.as_str().to_owned(),
            credential.fingerprint().to_owned(),
        );
        (*host == ForgeHost::github()
            && !self.inner.planning.rejected(&key, self.inner.clock.now()))
        .then_some(key)
    }

    /// The answer to `query`, which names planning statuses: none where
    /// they may not be asked of `host` now, or it refuses them, in which case
    /// the caller asks without them.
    pub(super) async fn with_planning(
        &self,
        host: &ForgeHost,
        query: &str,
        variables: Value,
        priority: Priority,
        credential: &ForgeCredential,
    ) -> Result<Option<Value>, IssueError> {
        let Some(key) = self.planning_key(host, credential) else {
            return Ok(None);
        };
        match self
            .graphql(host, query, variables, priority, Some(credential))
            .await
        {
            Ok(data) => Ok(Some(data)),
            Err(error) if refuses_planning(&error) => {
                self.inner.planning.reject(key, self.inner.clock.now());
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The planning status of the issue at `coordinates` and those it may
    /// move to; none where its repository offers none, or they could not be
    /// read.
    pub(super) async fn planning(
        &self,
        coordinates: &Coordinates,
        credential: &ForgeCredential,
        priority: Priority,
    ) -> Option<Planning> {
        let data = self
            .with_planning(
                &coordinates.host,
                &planning_query(),
                coordinates.variables(),
                priority,
                credential,
            )
            .await
            .ok()??;
        Planning::read(&data)
    }

    /// Moves the issue GraphQL names `issue_id` to the planning status
    /// `status_id`.
    pub(super) async fn set_status(
        &self,
        host: &ForgeHost,
        issue_id: &str,
        status_id: &str,
        priority: Priority,
        credential: &ForgeCredential,
    ) -> Result<(), IssueError> {
        let data = self
            .graphql(
                host,
                SET_STATUS,
                json!({ "issue": issue_id, "status": status_id }),
                priority,
                Some(credential),
            )
            .await?;
        if data["setIssueStatus"].is_null() {
            return Err(IssueError::new(
                IssueErrorKind::Forbidden,
                "GitHub did not move the issue to that status",
            ));
        }
        Ok(())
    }
}
