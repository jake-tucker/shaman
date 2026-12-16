//! Workflows are addressed independently of pull requests (ADR-0125).

use serde_json::{Value, json};

use super::{
    Asked, ForgeServices,
    reading::AGENT,
    telling::{self, CHECK_LOG},
};
use crate::{
    broker::tools::{BrokerTools, ToolRefusal},
    forge::{
        ForgeError,
        ci::{LOG_CHARS, MOST_TAIL_LINES, TAIL_LINES},
        workflows::{Details, Repository, Run, RunFilter, Target, parse_run_url},
    },
    protocol::{ForgeErrorKind, ServerWatchSummary},
    server::WatchRefusal,
};

impl BrokerTools {
    async fn workflow_repository(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Repository, ToolRefusal> {
        let host = asked.given.line("host", 255)?;
        let repository = asked.given.line("repository", 255)?;
        let workspace_id = asked.given.workspace()?;
        let workspace = if let Some(id) = workspace_id {
            Some(
                self.sessions
                    .listed_workspaces()
                    .into_iter()
                    .find(|w| w.id == id)
                    .ok_or_else(|| ToolRefusal::new("No workspace has that id."))?,
            )
        } else {
            self.own_stand(asked)?.map(|stand| stand.workspace)
        };
        let own = match workspace {
            Some(workspace) => services.pull_requests.own_repositories(&workspace).await,
            None => Vec::new(),
        };
        let mut selected = own.iter().filter(|own| {
            host.as_ref()
                .is_none_or(|host| own.host.as_str().eq_ignore_ascii_case(host))
        });
        let preferred = selected
            .clone()
            .find(|own| {
                repository
                    .as_ref()
                    .is_some_and(|name| own.repository.eq_ignore_ascii_case(name))
            })
            .or_else(|| selected.next());
        let host = host
            .as_deref()
            .or_else(|| preferred.map(|own| own.host.as_str()))
            .unwrap_or("github.com");
        let repository = repository
            .as_deref()
            .or_else(|| preferred.map(|own| own.repository.as_str()))
            .ok_or_else(|| {
                asked
                    .given
                    .needs("repository", "a GitHub repository as owner/name")
            })?;
        Repository::new(host, repository).map_err(|error| telling::forge_refusal(&error))
    }

    pub(super) async fn list_workflows(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let repo = self.workflow_repository(services, asked).await?;
        let workflows = services
            .pull_requests
            .forge()
            .workflows(&repo, AGENT)
            .await
            .map_err(|error| telling::forge_refusal(&error))?;
        let mut told = json!({"host":repo.host,"repository":repo.repository,"note":note()});
        told["workflows"] = workflows
            .iter()
            .take(telling::MOST_LISTED)
            .map(|workflow| {
                json!({
                    "id":workflow.id,"name":telling::their_name(CHECK_LOG,&workflow.name),
                    "path":telling::their_name(CHECK_LOG,&workflow.path),"enabled":workflow.enabled,
                })
            })
            .collect();
        telling::marked(
            &mut told,
            "truncated",
            workflows.len() > telling::MOST_LISTED,
        );
        Ok(told)
    }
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
    asked.given.line("workflow", 255)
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

impl BrokerTools {
    pub(super) async fn list_workflow_runs(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let repo = self.workflow_repository(services, asked).await?;
        let filter = filter(asked)?;
        let page = asked
            .given
            .whole("page", 1, 1_000_000)?
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1);
        let (runs, more) = services
            .pull_requests
            .forge()
            .workflow_runs_page(&repo, &filter, page, AGENT)
            .await
            .map_err(|e| telling::forge_refusal(&e))?;
        let mut told = json!({"host":repo.host,"repository":repo.repository,"note":note()});
        told["runs"] = runs.iter().map(run_summary).collect();
        telling::with(&mut told, "next_page", more.then_some(page + 1));
        Ok(told)
    }

    async fn named_run(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<(Repository, u64, Option<u32>), ToolRefusal> {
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
            let (repo, id, from_url) =
                parse_run_url(&url).map_err(|e| telling::forge_refusal(&e))?;
            if from_url.is_some() && attempt.is_some() && from_url != attempt {
                return Err(ToolRefusal::new(
                    "The URL and attempt name different attempts.",
                ));
            }
            return Ok((repo, id, attempt.or(from_url)));
        }
        let id =
            id.ok_or_else(|| given.needs("run_id", "the workflow run ID or its URL in `url`"))?;
        Ok((
            self.workflow_repository(services, asked).await?,
            id,
            attempt,
        ))
    }

    async fn read_attempt(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<(Repository, Details), ToolRefusal> {
        let (repo, id, attempt) = self.named_run(services, asked).await?;
        let details = services
            .pull_requests
            .forge()
            .workflow_run(&repo, id, attempt, AGENT)
            .await
            .map_err(|e| telling::forge_refusal(&e))?;
        if attempt.is_some_and(|a| a != details.run.attempt) {
            return Err(ToolRefusal::new("That attempt has not started yet."));
        }
        Ok((repo, details))
    }

    pub(super) async fn read_workflow_run(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let (_, details) = self.read_attempt(services, asked).await?;
        Ok(run_details(&details))
    }

    pub(super) async fn read_workflow_logs(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let job_id = asked.given.whole("job_id", 1, u64::MAX)?;
        let lines = asked
            .given
            .whole("tail_lines", 1, u64::from(MOST_TAIL_LINES))?
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(TAIL_LINES as usize);
        let (repo, details) = self.read_attempt(services, asked).await?;
        let host = repo.host().map_err(|e| telling::forge_refusal(&e))?;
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
            let mut entry = json!({"id":job.id,"name":telling::their_name(CHECK_LOG,&job.name)});
            match services
                .pull_requests
                .forge()
                .workflow_job_log(&host, &repo.repository, job.id, lines, AGENT)
                .await
            {
                Ok((log, cut)) => {
                    let (quoted, longer) = telling::quoted(CHECK_LOG, &log, LOG_CHARS * 4);
                    entry["log"] = json!(quoted);
                    telling::marked(&mut entry, "truncated", cut || longer);
                }
                Err(error) if error.kind == ForgeErrorKind::NotFound => {
                    entry["detail"] = json!("The log is unavailable or has expired.");
                }
                Err(error) => return Err(telling::forge_refusal(&error)),
            }
            jobs.push(entry);
        }
        if job_id.is_some() && jobs.is_empty() {
            return Err(ToolRefusal::new(
                "That job does not belong to this attempt.",
            ));
        }
        Ok(json!({"jobs":jobs,"url":details.run.url,"attempt":details.run.attempt,"note":note()}))
    }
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
        if run.status != "completed" || attempt.is_some_and(|a| a != run.attempt) {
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
