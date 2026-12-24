//! The same bounded Actions reads for local agents and paired Sidekicks.
//! Resolve the repository against the workspaces of the server being asked.

use axum::{
    Json,
    extract::{Request, State},
    response::{IntoResponse, Response},
};

use super::{
    AppState, PullRequestRefusal, PullRequests, Within, decode_session_command,
    pull_request_tools::{fits, refusal_response},
};
use crate::{
    forge::{
        Priority,
        ci::{MOST_TAIL_LINES, TAIL_LINES},
        workflows::{Repository, RunFilter},
    },
    protocol::{
        ForgeErrorKind, WorkflowJobLog, WorkflowRead, WorkflowReadRequest, WorkflowReading,
        WorkflowRepository,
    },
};

impl PullRequests {
    pub(crate) async fn workflow_repository(
        &self,
        target: &WorkflowRepository,
        within: Within<'_>,
    ) -> Result<Repository, PullRequestRefusal> {
        let host = target.host.as_deref();
        let repository = target.repository.as_deref();
        fits("host", host, 255)?;
        fits("repository", repository, 255)?;
        let named = target
            .workspace_id
            .as_ref()
            .map(|id| self.workspace_named(id))
            .transpose()?;
        let own = match named.as_ref().or(within.workspace) {
            Some(workspace) => self.own_repositories(workspace).await,
            None => Vec::new(),
        };
        let mut selected = own
            .iter()
            .filter(|own| host.is_none_or(|host| own.host.as_str().eq_ignore_ascii_case(host)));
        let preferred = selected
            .clone()
            .find(|own| repository.is_some_and(|name| own.repository.eq_ignore_ascii_case(name)))
            .or_else(|| selected.next());
        let host = host
            .or_else(|| preferred.map(|own| own.host.as_str()))
            .unwrap_or("github.com");
        let repository = repository
            .or_else(|| preferred.map(|own| own.repository.as_str()))
            .ok_or_else(|| {
                PullRequestRefusal::Invalid(
                    "Give a repository as owner/name or name a workspace with a GitHub repository."
                        .into(),
                )
            })?;
        Ok(Repository::new(host, repository)?)
    }

    pub(crate) async fn read_workflow(
        &self,
        request: WorkflowReadRequest,
        within: Within<'_>,
    ) -> Result<WorkflowReading, PullRequestRefusal> {
        let repo = self.workflow_repository(&request.target, within).await?;
        let forge = self.forge();
        let priority = Priority::Broker;
        match request.read {
            WorkflowRead::Workflows => {
                let workflows = forge.workflows(&repo, priority).await?;
                Ok(WorkflowReading::Workflows {
                    host: repo.host,
                    repository: repo.repository,
                    workflows,
                })
            }
            WorkflowRead::Runs {
                workflow,
                head_sha,
                branch,
                event,
                status,
                page,
            } => {
                fits("workflow", workflow.as_deref(), 255)?;
                fits("head_sha", head_sha.as_deref(), 64)?;
                fits("branch", branch.as_deref(), 300)?;
                fits("event", event.as_deref(), 100)?;
                fits("status", status.as_deref(), 100)?;
                if !(1..=1_000_000).contains(&page) {
                    return Err(PullRequestRefusal::Invalid("Invalid page number.".into()));
                }
                let filter = RunFilter {
                    workflow,
                    head_sha,
                    branch,
                    event,
                    status,
                    created_after: None,
                };
                let (runs, more) = forge
                    .workflow_runs_page(&repo, &filter, page, priority)
                    .await?;
                Ok(WorkflowReading::Runs {
                    host: repo.host,
                    repository: repo.repository,
                    runs,
                    next_page: more.then_some(page + 1),
                })
            }
            WorkflowRead::Run { id, attempt } | WorkflowRead::Logs { id, attempt, .. } => {
                if id == 0 || attempt == Some(0) {
                    return Err(PullRequestRefusal::Invalid(
                        "Use positive run IDs and attempt numbers.".into(),
                    ));
                }
                let details = forge.workflow_run(&repo, id, attempt, priority).await?;
                if attempt.is_some_and(|a| a != details.run.attempt) {
                    return Err(PullRequestRefusal::Invalid(
                        "That attempt has not started yet.".into(),
                    ));
                }
                let WorkflowRead::Logs {
                    job_id, tail_lines, ..
                } = request.read
                else {
                    return Ok(WorkflowReading::Run { details });
                };
                let lines = tail_lines.unwrap_or(TAIL_LINES).clamp(1, MOST_TAIL_LINES) as usize;
                let host = repo.host()?;
                let mut jobs = Vec::new();
                for job in details
                    .jobs
                    .iter()
                    .filter(|job| match job_id {
                        Some(id) => job.id == id,
                        None => job.failed(),
                    })
                    .take(5)
                {
                    let (log, truncated) = match forge
                        .workflow_job_log(&host, &repo.repository, job.id, lines, priority)
                        .await
                    {
                        Ok((log, cut)) => (Some(log), cut),
                        Err(error) if error.kind == ForgeErrorKind::NotFound => (None, false),
                        Err(error) => return Err(error.into()),
                    };
                    jobs.push(WorkflowJobLog {
                        id: job.id,
                        name: job.name.clone(),
                        log,
                        truncated,
                    });
                }
                if job_id.is_some() && jobs.is_empty() {
                    return Err(PullRequestRefusal::Invalid(
                        "That job does not belong to this attempt.".into(),
                    ));
                }
                Ok(WorkflowReading::Logs {
                    url: details.run.url,
                    attempt: details.run.attempt,
                    jobs,
                })
            }
        }
    }
}

pub(super) async fn read_route(State(state): State<AppState>, request: Request) -> Response {
    let request =
        match decode_session_command::<WorkflowReadRequest>(&state, request, "workflow").await {
            Ok(request) => request,
            Err(response) => return response,
        };
    match state
        .pull_requests
        .read_workflow(request, Within::default())
        .await
    {
        Ok(reading) => Json(reading).into_response(),
        Err(refusal) => refusal_response(&state, refusal),
    }
}
