//! Read-only GitHub Actions requests for a peer's Sidekick (ADR-0112, ADR-0125).
//! The serving server resolves its own workspaces and supplies its credentials.

use serde::{Deserialize, Serialize};

use crate::{SessionTimestamp, WorkspaceId};

pub const WORKFLOW_READ_PATH: &str = "/v1/workflows/read";

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowRepository {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<WorkspaceId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowReadRequest {
    pub target: WorkflowRepository,
    pub read: WorkflowRead,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowRead {
    Workflows,
    Runs {
        workflow: Option<String>,
        head_sha: Option<String>,
        branch: Option<String>,
        event: Option<String>,
        status: Option<String>,
        page: u32,
    },
    Run {
        id: u64,
        attempt: Option<u32>,
    },
    Logs {
        id: u64,
        attempt: Option<u32>,
        job_id: Option<u64>,
        tail_lines: Option<u32>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(extend("x-unknown-kinds" = "tolerated")))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowReading {
    Workflows {
        host: String,
        repository: String,
        workflows: Vec<Workflow>,
    },
    Runs {
        host: String,
        repository: String,
        runs: Vec<WorkflowRun>,
        next_page: Option<u32>,
    },
    Run {
        details: WorkflowDetails,
    },
    Logs {
        url: String,
        attempt: u32,
        jobs: Vec<WorkflowJobLog>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowJobLog {
    pub id: u64,
    pub name: String,
    pub log: Option<String>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Workflow {
    pub id: u64,
    pub name: String,
    pub path: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowRun {
    pub id: u64,
    pub attempt: u32,
    pub name: String,
    pub url: String,
    pub branch: Option<String>,
    pub head_sha: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub event: String,
    pub created_at: SessionTimestamp,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowJob {
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
}

impl WorkflowJob {
    pub fn failed(&self) -> bool {
        matches!(
            self.conclusion.as_deref(),
            Some("failure" | "timed_out" | "action_required" | "startup_failure")
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct WorkflowDetails {
    pub run: WorkflowRun,
    pub jobs: Vec<WorkflowJob>,
    pub approvals: Vec<String>,
}

impl WorkflowRun {
    pub fn completed(&self) -> bool {
        self.status == "completed"
    }
}
