//! Workflows are addressed independently of pull requests (ADR-0125).

use serde_json::{Value, json};

use super::{
    Asked, ForgeServices, ForgeTool,
    reading::{AGENT, within},
    telling::{self, CHECK_LOG},
};
use crate::{
    broker::tools::{BrokerTools, ToolRefusal},
    forge::{
        ForgeError,
        ci::{LOG_CHARS, MOST_TAIL_LINES},
        workflows::{Details, Repository, Run, RunFilter, Target, parse_run_url},
    },
    protocol::{
        ForgeErrorKind, Outlook, ServerWatchSummary, WORKFLOW_READ_PATH, WorkflowRead,
        WorkflowReadRequest, WorkflowReading, WorkflowRepository,
    },
    server::WatchRefusal,
};

fn repository_target(asked: &Asked<'_>) -> Result<WorkflowRepository, ToolRefusal> {
    Ok(WorkflowRepository {
        host: asked.given.line("host", 255)?,
        repository: asked.given.line("repository", 255)?,
        workspace_id: asked.given.workspace()?,
    })
}

impl BrokerTools {
    async fn resolve_workflow_repository(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
        target: WorkflowRepository,
    ) -> Result<Repository, ToolRefusal> {
        let stand = self.own_stand(asked)?;
        services
            .pull_requests
            .workflow_repository(&target, within(stand.as_ref()))
            .await
            .map_err(telling::pull_request_refusal)
    }

    async fn workflow_repository(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Repository, ToolRefusal> {
        self.resolve_workflow_repository(services, asked, repository_target(asked)?)
            .await
    }

    async fn named_run(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<(Repository, u64, Option<u32>), ToolRefusal> {
        let (target, id, attempt) = run_target(asked)?;
        Ok((
            self.resolve_workflow_repository(services, asked, target)
                .await?,
            id,
            attempt,
        ))
    }

    pub(super) async fn read_workflows(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let (target, read) = match asked.tool {
            ForgeTool::ListWorkflows => (repository_target(asked)?, WorkflowRead::Workflows),
            ForgeTool::ListWorkflowRuns => {
                let filter = filter(asked)?;
                let page = asked
                    .given
                    .whole("page", 1, 1_000_000)?
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(1);
                (
                    repository_target(asked)?,
                    WorkflowRead::Runs {
                        workflow: filter.workflow,
                        head_sha: filter.head_sha,
                        branch: filter.branch,
                        event: filter.event,
                        status: filter.status,
                        page,
                    },
                )
            }
            ForgeTool::ReadWorkflowRun => {
                let (target, id, attempt) = run_target(asked)?;
                (target, WorkflowRead::Run { id, attempt })
            }
            ForgeTool::ReadWorkflowLogs => {
                let (target, id, attempt) = run_target(asked)?;
                let job_id = asked.given.whole("job_id", 1, u64::MAX)?;
                let tail_lines = asked
                    .given
                    .whole("tail_lines", 1, u64::from(MOST_TAIL_LINES))?
                    .and_then(|n| u32::try_from(n).ok());
                (
                    target,
                    WorkflowRead::Logs {
                        id,
                        attempt,
                        job_id,
                        tail_lines,
                    },
                )
            }
            _ => unreachable!("only the four Actions reads"),
        };
        let request = WorkflowReadRequest { target, read };
        let reading = match asked.origin()? {
            Outlook::Remote(remote) => self
                .operations
                .ask_forge_at(&remote, WORKFLOW_READ_PATH, &request)
                .await
                .map_err(telling::remote_refusal)?,
            Outlook::Local => {
                let stand = self.own_stand(asked)?;
                services
                    .pull_requests
                    .read_workflow(request, within(stand.as_ref()))
                    .await
                    .map_err(telling::pull_request_refusal)?
            }
        };
        told_reading(asked.tool, reading)
    }
}

fn told_reading(tool: ForgeTool, reading: WorkflowReading) -> Result<Value, ToolRefusal> {
    match (tool, reading) {
        (
            ForgeTool::ListWorkflows,
            WorkflowReading::Workflows {
                host,
                repository,
                workflows,
            },
        ) => {
            let mut told = json!({"host":host,"repository":repository,"note":note()});
            told["workflows"] = workflows.iter().take(telling::MOST_LISTED).map(|workflow| {
                json!({
                    "id":workflow.id,"name":telling::their_name(CHECK_LOG,&workflow.name),
                    "path":telling::their_name(CHECK_LOG,&workflow.path),"enabled":workflow.enabled,
                })
            }).collect();
            telling::marked(
                &mut told,
                "truncated",
                workflows.len() > telling::MOST_LISTED,
            );
            Ok(told)
        }
        (
            ForgeTool::ListWorkflowRuns,
            WorkflowReading::Runs {
                host,
                repository,
                runs,
                next_page,
            },
        ) => {
            let mut told = json!({"host":host,"repository":repository,"note":note()});
            told["runs"] = runs.iter().take(30).map(run_summary).collect();
            telling::with(&mut told, "next_page", next_page);
            Ok(told)
        }
        (ForgeTool::ReadWorkflowRun, WorkflowReading::Run { details }) => Ok(run_details(&details)),
        (ForgeTool::ReadWorkflowLogs, WorkflowReading::Logs { jobs, url, attempt }) => {
            let mut listed = Vec::new();
            for job in jobs.into_iter().take(5) {
                let mut entry =
                    json!({"id":job.id,"name":telling::their_name(CHECK_LOG,&job.name)});
                if let Some(log) = job.log {
                    let (quoted, longer) = telling::quoted(CHECK_LOG, &log, LOG_CHARS * 4);
                    entry["log"] = json!(quoted);
                    telling::marked(&mut entry, "truncated", job.truncated || longer);
                } else {
                    entry["detail"] = json!("The log is unavailable or has expired.");
                }
                listed.push(entry);
            }
            Ok(json!({"jobs":listed,"url":url,"attempt":attempt,"note":note()}))
        }
        _ => Err(ToolRefusal::new(
            "The remote could not answer this workflow request. Check whether this server needs an update.",
        )),
    }
}

fn run_target(asked: &Asked<'_>) -> Result<(WorkflowRepository, u64, Option<u32>), ToolRefusal> {
    let given = asked.given;
    let attempt = given
        .whole("attempt", 1, u64::from(u32::MAX))?
        .and_then(|n| u32::try_from(n).ok());
    let id = given.whole("run_id", 1, u64::MAX)?;
    if let Some(url) = given.reference("url")? {
        if id.is_some()
            || ["host", "repository", "workspace_id"]
                .iter()
                .any(|key| asked.call.arguments.contains_key(*key))
        {
            return Err(ToolRefusal::new(
                "Use either a run URL or a run ID with its repository.",
            ));
        }
        let (repo, id, from_url) = parse_run_url(&url).map_err(|e| telling::forge_refusal(&e))?;
        if from_url.is_some() && attempt.is_some() && from_url != attempt {
            return Err(ToolRefusal::new(
                "The URL and attempt name different attempts.",
            ));
        }
        return Ok((
            WorkflowRepository {
                host: Some(repo.host),
                repository: Some(repo.repository),
                workspace_id: None,
            },
            id,
            attempt.or(from_url),
        ));
    }
    let id = id.ok_or_else(|| given.needs("run_id", "the workflow run ID or its URL in `url`"))?;
    Ok((repository_target(asked)?, id, attempt))
}

fn filter(asked: &Asked<'_>) -> Result<RunFilter, ToolRefusal> {
    let given = asked.given;
    Ok(RunFilter {
        workflow: workflow_name(asked)?,
        head_sha: given.commit("head_sha")?,
        branch: given.branch("branch")?,
        event: given.line("event", 100)?,
        status: given.line("status", 100)?,
        created_after: None,
    })
}

fn workflow_name(asked: &Asked<'_>) -> Result<Option<String>, ToolRefusal> {
    if let Some(id) = asked
        .call
        .arguments
        .get("workflow")
        .and_then(Value::as_u64)
        .filter(|id| *id > 0)
    {
        return Ok(Some(id.to_string()));
    }
    asked
        .given
        .line("workflow", 255)?
        .map(|name| {
            crate::forge::workflows::workflow_segment(&name)
                .map(str::to_owned)
                .map_err(|error| telling::forge_refusal(&error))
        })
        .transpose()
}

fn note() -> String {
    telling::note(CHECK_LOG, "on GitHub")
}

fn run_summary(run: &Run) -> Value {
    let mut told = json!(run);
    told["name"] = json!(telling::their_name(CHECK_LOG, &run.name));
    told["created_at"] = json!(telling::moment(run.created_at));
    told
}

fn run_details(details: &Details) -> Value {
    let jobs = details
        .jobs
        .iter()
        .take(telling::MOST_LISTED)
        .map(|job| {
            let mut item = json!(job);
            item["name"] = json!(telling::their_name(CHECK_LOG, &job.name));
            item
        })
        .collect::<Vec<_>>();
    let approvals = details
        .approvals
        .iter()
        .take(telling::MOST_LISTED)
        .map(|name| telling::their_name(CHECK_LOG, name))
        .collect::<Vec<_>>();
    json!({"run":run_summary(&details.run),"jobs":jobs,"approvals":approvals,
           "truncated":jobs.len()<details.jobs.len() || approvals.len()<details.approvals.len(),"note":note()})
}

fn write_error(error: ForgeError) -> ToolRefusal {
    if matches!(
        error.kind,
        ForgeErrorKind::UpstreamUnavailable | ForgeErrorKind::Unknown
    ) {
        return ToolRefusal::new(
            "The workflow request may have succeeded. Check its status before trying again.",
        );
    }
    telling::forge_refusal(&error)
}

fn next(asked: &Asked<'_>) -> &'static str {
    if asked.call.profile.forge().subagent {
        "Give the run URL and attempt in your report so the session can watch it."
    } else {
        "To follow this attempt call watch_workflow_run with its URL and attempt, then end \
         your turn. For the whole pull request use watch_pull_request."
    }
}

impl BrokerTools {
    /// Check the live workspace remotes against the session's pinned set,
    /// even for an explicit URL. No host redirects are followed on writes.
    async fn may_run_workflow(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
        repo: &Repository,
    ) -> Result<(), ToolRefusal> {
        let stand = self
            .own_stand(asked)?
            .ok_or_else(|| ToolRefusal::new("Only a workspace agent can run a workflow."))?;
        let writable = services.pull_requests.writable(&stand).await;
        if !writable
            .own
            .iter()
            .any(|own| own.host.as_str() == repo.host && own.repository == repo.repository)
        {
            if let Some(moved) = writable.moved {
                return Err(ToolRefusal::new(moved.to_agent()));
            }
            return Err(ToolRefusal::new(format!(
                "{} is outside your workspace and read-only to you.",
                repo.repository
            )));
        }
        self.may_write(asked, false).await
    }

    pub(super) async fn dispatch_workflow(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let workflow = workflow_name(asked)?.ok_or_else(|| {
            asked
                .given
                .needs("workflow", "the workflow file name or ID")
        })?;
        let git_ref = asked
            .given
            .branch("ref")?
            .ok_or_else(|| asked.given.needs("ref", "a branch or tag name"))?;
        let inputs = asked.call.arguments.get("inputs").cloned();
        if let Some(inputs) = &inputs
            && !inputs.as_object().is_some_and(|map| {
                map.len() <= 25
                    && map.iter().all(|(name, v)| {
                        !name.is_empty()
                            && name.len() <= 255
                            && matches!(v, Value::Bool(_) | Value::String(_) | Value::Number(_))
                    })
                    && inputs.to_string().len() <= 65535
            })
        {
            return Err(asked.given.refused(
                "inputs",
                "an object of up to 25 string, boolean or number values within 65,535 bytes",
            ));
        }
        let repo = self.workflow_repository(services, asked).await?;
        self.may_run_workflow(services, asked, &repo).await?;
        let forge = services.pull_requests.forge().clone();
        let target = repo.clone();
        let id = super::writing::seen_through(async move {
            forge
                .dispatch_workflow(&target, &workflow, &git_ref, inputs, AGENT)
                .await
        })
        .await?
        .map_err(write_error)?;
        Ok(match id {
            Some(id) => {
                json!({"dispatched":true,"run_id":id,"url":repo.run_url(id),"attempt":1,"next":next(asked)})
            }
            None => {
                json!({
                    "dispatched": true,
                    "run_id": null,
                    "detail": "GitHub accepted the request without identifying the run. Do not \
                               dispatch again or guess the run from the newest result."
                })
            }
        })
    }

    pub(super) async fn rerun_workflow_run(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let (repo, id, attempt) = self.named_run(services, asked).await?;
        let all = asked.given.choice("jobs", &["failed", "all"])? == Some("all");
        self.may_run_workflow(services, asked, &repo).await?;
        let forge = services.pull_requests.forge().clone();
        let run = forge
            .current_run(&repo, id, AGENT)
            .await
            .map_err(|e| telling::forge_refusal(&e))?;
        if !run.completed() || attempt.is_some_and(|a| a != run.attempt) {
            return Err(ToolRefusal::new(
                "Only the latest completed attempt can be run again. Read the run to see where it stands.",
            ));
        }
        let attempt = run
            .attempt
            .checked_add(1)
            .ok_or_else(|| ToolRefusal::new("The attempt number is too large."))?;
        self.may_run_workflow(services, asked, &repo).await?;
        super::writing::seen_through(
            async move { forge.rerun_workflow(&repo, id, all, AGENT).await },
        )
        .await?
        .map_err(write_error)?;
        Ok(json!({"started":true,"run_id":id,"url":run.url,"attempt":attempt,"next":next(asked)}))
    }
}

fn watch_summary(watch: &ServerWatchSummary) -> Value {
    json!({"watch_id":watch.id,"kind":watch.kind,
        "description":telling::their_name(CHECK_LOG,&watch.description),
        "status":telling::their_name(CHECK_LOG,&watch.status),
        "started_at":telling::moment(watch.started_at),"url":watch.url})
}

impl BrokerTools {
    pub(super) fn list_watches(&self, asked: &Asked<'_>) -> Result<Value, ToolRefusal> {
        let watches = self
            .sessions
            .server_watches(asked.call.caller.session_id())
            .map_err(telling::pull_request_link_refusal)?;
        Ok(json!({"watches":watches.iter().map(watch_summary).collect::<Vec<_>>(),"note":note()}))
    }

    pub(super) fn unwatch_workflow_run(&self, asked: &Asked<'_>) -> Result<Value, ToolRefusal> {
        let id = asked
            .given
            .reference("watch_id")?
            .ok_or_else(|| asked.given.needs("watch_id", "an ID from list_watches"))?;
        let stopped = self
            .sessions
            .stop_workflow_watch(asked.call.caller.session_id(), &id)
            .map_err(telling::pull_request_link_refusal)?;
        Ok(json!({"watch_id":id,"stopped":stopped,"watching":false}))
    }

    pub(super) async fn watch_workflow_run(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let timeout = asked.given.whole("timeout_seconds", 1, u64::MAX / 1000)?;
        let filter = filter(asked)?;
        let target = if filter == RunFilter::default() {
            let (repo, id, attempt) = self.named_run(services, asked).await?;
            Target::Run { repo, id, attempt }
        } else {
            if filter.workflow.is_none()
                || (filter.head_sha.is_some() == filter.branch.is_some())
                || ["url", "run_id", "attempt"]
                    .iter()
                    .any(|key| asked.call.arguments.contains_key(*key))
            {
                return Err(ToolRefusal::new(
                    "Give a run URL or ID, or a workflow with either head_sha or branch. Use event only with a workflow search.",
                ));
            }
            Target::Search {
                repo: self.workflow_repository(services, asked).await?,
                filter,
            }
        };
        let answer = services
            .pull_requests
            .watch_workflow(asked.call.caller.session_id(), target, timeout, AGENT, None)
            .await
            .map_err(|refusal| match refusal {
                WatchRefusal::Link(refusal) => telling::pull_request_link_refusal(refusal),
                WatchRefusal::Forge(error) => telling::forge_refusal(&error),
                WatchRefusal::PastCeiling(past) => ToolRefusal::new(past.to_string()),
            })?;
        if let Some(watch) = answer.watch {
            let mut told = watch_summary(&watch);
            told["watching"] = json!(true);
            told["note"] = json!(note());
            told["next"] = json!(
                "End your turn when waiting. Shaman will wake you. No need to poll or register \
                 again. Leave deployment approvals to the user."
            );
            return Ok(told);
        }
        if let Some(details) = answer.completed {
            return Ok(json!({"watching":false,"completed":run_details(&details)}));
        }
        let candidates = answer
            .candidates
            .iter()
            .take(telling::MOST_LISTED)
            .map(run_summary)
            .collect::<Vec<_>>();
        Ok(json!({
            "watching": false,
            "candidates": candidates,
            "truncated": answer.candidates.len() > candidates.len(),
            "note": note(),
            "next": "Several runs matched. Choose the intended run by URL or narrow your search."
        }))
    }
}
