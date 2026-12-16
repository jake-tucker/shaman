//! GitHub Actions (ADR-0125). A run keeps its ID across attempts. Pin the
//! attempt before reading jobs so a rerun cannot change what a watch sees.

use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    ApiAnswer, ApiRequest, FRESHNESS_CEILING, Forge, ForgeError, ForgeHost, Priority,
    hygiene::clean_line, is_repository_word, pull_requests::moment,
};
use crate::protocol::{ForgeErrorKind, SessionTimestamp};

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) struct Repository {
    pub(crate) host: String,
    pub(crate) repository: String,
}

fn invalid(why: &str) -> ForgeError {
    ForgeError::new(ForgeErrorKind::NotFound, why)
}

fn unreadable() -> ForgeError {
    ForgeError::new(
        ForgeErrorKind::UpstreamUnavailable,
        "GitHub returned incomplete workflow information.",
    )
}

impl Repository {
    pub(crate) fn new(host: &str, repository: &str) -> Result<Self, ForgeError> {
        let host = ForgeHost::parse(host).ok_or_else(|| invalid("Expected a GitHub host name."))?;
        if !repository
            .split_once('/')
            .is_some_and(|(owner, name)| is_repository_word(owner) && is_repository_word(name))
        {
            return Err(invalid("Expected a repository written owner/name."));
        }
        Ok(Self {
            host: host.to_string(),
            repository: repository.to_ascii_lowercase(),
        })
    }

    pub(crate) fn host(&self) -> Result<ForgeHost, ForgeError> {
        ForgeHost::parse(&self.host).ok_or_else(|| invalid("Expected a GitHub host name."))
    }

    fn path(&self, suffix: &str) -> String {
        format!("/repos/{}/actions/{suffix}", self.repository)
    }

    pub(crate) fn run_url(&self, id: u64) -> String {
        format!(
            "https://{}/{}/actions/runs/{id}",
            self.host, self.repository
        )
    }
}

/// An HTTPS GitHub run page, optionally naming an attempt.
pub(crate) fn parse_run_url(text: &str) -> Result<(Repository, u64, Option<u32>), ForgeError> {
    let bad = || {
        invalid("Expected a GitHub run URL such as https://github.com/owner/name/actions/runs/123.")
    };
    let url = Url::parse(text).map_err(|_| bad())?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(bad());
    }
    let host = url.host_str().ok_or_else(bad)?;
    let host = url
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}"));
    let parts = url
        .path()
        .trim_end_matches('/')
        .split('/')
        .collect::<Vec<_>>();
    let ["", owner, name, "actions", "runs", id, rest @ ..] = parts.as_slice() else {
        return Err(bad());
    };
    let attempt = match rest {
        [] => None,
        ["attempts", attempt] => Some(attempt.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?),
        _ => return Err(bad()),
    };
    Ok((
        Repository::new(&host, &format!("{owner}/{name}"))?,
        id.parse().ok().filter(|n| *n > 0).ok_or_else(bad)?,
        attempt,
    ))
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) struct RunFilter {
    pub(crate) workflow: Option<String>,
    pub(crate) head_sha: Option<String>,
    pub(crate) branch: Option<String>,
    pub(crate) event: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) created_after: Option<SessionTimestamp>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) enum Target {
    Run {
        repo: Repository,
        id: u64,
        attempt: Option<u32>,
    },
    Search {
        repo: Repository,
        filter: RunFilter,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Workflow {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) enabled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Run {
    pub(crate) id: u64,
    pub(crate) attempt: u32,
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) branch: Option<String>,
    pub(crate) head_sha: String,
    pub(crate) status: String,
    pub(crate) conclusion: Option<String>,
    pub(crate) event: String,
    pub(crate) created_at: SessionTimestamp,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Job {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) conclusion: Option<String>,
}

impl Job {
    pub(crate) fn failed(&self) -> bool {
        matches!(
            self.conclusion.as_deref(),
            Some("failure" | "timed_out" | "action_required" | "startup_failure")
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Details {
    pub(crate) run: Run,
    pub(crate) jobs: Vec<Job>,
    pub(crate) approvals: Vec<String>,
}

fn line(item: &Value, key: &str) -> Result<String, ForgeError> {
    item[key]
        .as_str()
        .map(|s| clean_line(s, 300))
        .ok_or_else(unreadable)
}

fn optional(item: &Value, key: &str) -> Option<String> {
    item[key].as_str().map(|s| clean_line(s, 300))
}

fn id_of(item: &Value) -> Result<u64, ForgeError> {
    item["id"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(unreadable)
}

impl Forge {
    pub(crate) fn workflow_now(&self) -> SessionTimestamp {
        self.inner.clock.now()
    }

    async fn actions_get(
        &self,
        repo: &Repository,
        path: &str,
        priority: Priority,
    ) -> Result<ApiAnswer, ForgeError> {
        let request = ApiRequest::get(repo.host()?, &repo.path(path)).priority(priority);
        let answer = self.revalidated(request, FRESHNESS_CEILING).await?;
        if answer.status != 200 {
            return Err(ForgeError::new(
                ForgeErrorKind::UnsupportedHostFeature,
                format!(
                    "GitHub refused the workflow request (HTTP {}).",
                    answer.status
                ),
            ));
        }
        Ok(answer)
    }

    /// Stay on the original host and path, even if an answer links elsewhere.
    /// Never choose a run from an incomplete set of search results.
    async fn action_pages<T>(
        &self,
        repo: &Repository,
        path: &str,
        key: &str,
        priority: Priority,
        parse: impl Fn(&Value) -> Result<T, ForgeError>,
    ) -> Result<Vec<T>, ForgeError> {
        let mut items = Vec::new();
        let separator = if path.contains('?') { '&' } else { '?' };
        for page in 1..=10 {
            let answer = self
                .actions_get(
                    repo,
                    &format!("{path}{separator}per_page=100&page={page}"),
                    priority,
                )
                .await?;
            let data: Value = answer.json()?;
            for value in data[key].as_array().ok_or_else(unreadable)? {
                items.push(parse(value)?);
            }
            if answer.next_page.is_none() {
                if data["total_count"]
                    .as_u64()
                    .is_some_and(|total| total > items.len() as u64)
                {
                    break;
                }
                return Ok(items);
            }
        }
        Err(ForgeError::new(
            ForgeErrorKind::UnsupportedHostFeature,
            "GitHub did not return the complete list. Narrow the search.",
        ))
    }

    pub(crate) async fn workflows(
        &self,
        repo: &Repository,
        priority: Priority,
    ) -> Result<Vec<Workflow>, ForgeError> {
        self.action_pages(repo, "workflows", "workflows", priority, |item| {
            Ok(Workflow {
                id: id_of(item)?,
                name: line(item, "name")?,
                path: line(item, "path")?,
                enabled: line(item, "state")? == "active",
            })
        })
        .await
    }
}

impl Run {
    fn read(repo: &Repository, item: &Value) -> Result<Self, ForgeError> {
        let id = id_of(item)?;
        let attempt = item["run_attempt"]
            .as_u64()
            .and_then(|a| u32::try_from(a).ok())
            .filter(|n| *n > 0)
            .ok_or_else(unreadable)?;
        let created_at = item["created_at"]
            .as_str()
            .and_then(moment)
            .ok_or_else(unreadable)?;
        if let Some(url) = item["html_url"].as_str() {
            let (named, run_id, _) = parse_run_url(url).map_err(|_| unreadable())?;
            if named != *repo || run_id != id {
                return Err(unreadable());
            }
        }
        Ok(Self {
            id,
            attempt,
            created_at,
            name: optional(item, "name")
                .or_else(|| optional(item, "path"))
                .unwrap_or_else(|| format!("Run {id}")),
            url: repo.run_url(id),
            branch: optional(item, "head_branch"),
            head_sha: line(item, "head_sha")?,
            status: line(item, "status")?,
            conclusion: optional(item, "conclusion"),
            event: line(item, "event")?,
        })
    }
}

fn workflow_segment(workflow: &str) -> Result<&str, ForgeError> {
    let workflow = workflow
        .strip_prefix(".github/workflows/")
        .unwrap_or(workflow);
    if !is_repository_word(workflow) {
        return Err(invalid(
            "Use a workflow ID or file name such as release.yml.",
        ));
    }
    Ok(workflow)
}

impl RunFilter {
    /// Encode query values separately. A branch name may include `&` or `+`.
    fn path(&self, repo: &Repository) -> Result<String, ForgeError> {
        let path = match &self.workflow {
            Some(name) => format!("workflows/{}/runs", workflow_segment(name)?),
            None => "runs".to_owned(),
        };
        let mut url = Url::parse(&repo.host()?.endpoints().rest).map_err(|_| unreadable())?;
        for (key, value) in [
            ("head_sha", &self.head_sha),
            ("branch", &self.branch),
            ("event", &self.event),
            ("status", &self.status),
        ] {
            if let Some(value) = value {
                url.query_pairs_mut().append_pair(key, value);
            }
        }
        if let Some(at) = self.created_after {
            let date = time::OffsetDateTime::from_unix_timestamp(
                i64::try_from(at.0 / 1000).map_err(|_| unreadable())?,
            )
            .map_err(|_| unreadable())?
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| unreadable())?;
            url.query_pairs_mut()
                .append_pair("created", &format!(">{date}"));
        }
        Ok(match url.query() {
            Some(query) => format!("{path}?{query}"),
            None => path,
        })
    }

    fn matches(&self, run: &Run) -> bool {
        self.created_after.is_none_or(|at| run.created_at > at)
            && self
                .branch
                .as_ref()
                .is_none_or(|branch| run.branch.as_ref() == Some(branch))
            && self
                .head_sha
                .as_ref()
                .is_none_or(|sha| run.head_sha.eq_ignore_ascii_case(sha))
            && self.event.as_ref().is_none_or(|event| run.event == *event)
            && self.status.as_ref().is_none_or(|status| {
                run.status == *status || run.conclusion.as_ref() == Some(status)
            })
    }
}

impl Forge {
    /// All possible matches, newest first. Search watches must see matching
    /// runs that completed between sweeps, including earlier pages.
    pub(crate) async fn workflow_runs(
        &self,
        repo: &Repository,
        filter: &RunFilter,
        priority: Priority,
    ) -> Result<Vec<Run>, ForgeError> {
        let mut runs = self
            .action_pages(
                repo,
                &filter.path(repo)?,
                "workflow_runs",
                priority,
                |item| Run::read(repo, item),
            )
            .await?;
        runs.retain(|run| filter.matches(run));
        runs.sort_unstable_by_key(|run| std::cmp::Reverse((run.created_at, run.id)));
        runs.dedup_by_key(|run| run.id);
        Ok(runs)
    }

    pub(crate) async fn current_run(
        &self,
        repo: &Repository,
        id: u64,
        priority: Priority,
    ) -> Result<Run, ForgeError> {
        let answer = self
            .actions_get(repo, &format!("runs/{id}"), priority)
            .await?;
        let run = Run::read(repo, &answer.json()?)?;
        if run.id != id {
            return Err(unreadable());
        }
        Ok(run)
    }

    pub(crate) async fn workflow_run(
        &self,
        repo: &Repository,
        id: u64,
        attempt: Option<u32>,
        priority: Priority,
    ) -> Result<Details, ForgeError> {
        let run = self.workflow_attempt(repo, id, attempt, priority).await?;
        if attempt.is_some_and(|wanted| run.attempt < wanted) {
            return Ok(Details {
                run,
                jobs: vec![],
                approvals: vec![],
            });
        }
        self.workflow_details(repo, run, priority).await
    }

    /// When waiting for a rerun GitHub can still show the previous attempt.
    /// Callers compare the returned attempt number before reading its jobs.
    pub(crate) async fn workflow_attempt(
        &self,
        repo: &Repository,
        id: u64,
        attempt: Option<u32>,
        priority: Priority,
    ) -> Result<Run, ForgeError> {
        let mut run = self.current_run(repo, id, priority).await?;
        if let Some(attempt) = attempt
            && run.attempt > attempt
        {
            let answer = self
                .actions_get(repo, &format!("runs/{id}/attempts/{attempt}"), priority)
                .await?;
            run = Run::read(repo, &answer.json()?)?;
            if run.id != id || run.attempt != attempt {
                return Err(unreadable());
            }
        }
        Ok(run)
    }

    pub(crate) async fn workflow_details(
        &self,
        repo: &Repository,
        run: Run,
        priority: Priority,
    ) -> Result<Details, ForgeError> {
        let id = run.id;
        let jobs = self
            .action_pages(
                repo,
                &format!("runs/{id}/attempts/{}/jobs", run.attempt),
                "jobs",
                priority,
                |item| {
                    Ok(Job {
                        id: id_of(item)?,
                        name: line(item, "name")?,
                        status: line(item, "status")?,
                        conclusion: optional(item, "conclusion"),
                    })
                },
            )
            .await?;
        let mut approvals = Vec::new();
        if run.status == "waiting" {
            let pending: Vec<Value> = self
                .actions_get(repo, &format!("runs/{id}/pending_deployments"), priority)
                .await?
                .json()?;
            for item in pending {
                if item["reviewers"]
                    .as_array()
                    .is_some_and(|reviewers| !reviewers.is_empty())
                {
                    approvals.push(line(&item["environment"], "name")?);
                }
            }
            approvals.sort();
            approvals.dedup();
        }
        Ok(Details {
            run,
            jobs,
            approvals,
        })
    }
}

impl Forge {
    /// Listing shows one page even on repositories with years of history.
    /// Matching a watch uses the exhaustive search above.
    pub(crate) async fn workflow_runs_page(
        &self,
        repo: &Repository,
        filter: &RunFilter,
        page: u32,
        priority: Priority,
    ) -> Result<(Vec<Run>, bool), ForgeError> {
        let path = filter.path(repo)?;
        let separator = if path.contains('?') { '&' } else { '?' };
        let answer = self
            .actions_get(
                repo,
                &format!("{path}{separator}per_page=30&page={page}"),
                priority,
            )
            .await?;
        let data: Value = answer.json()?;
        let mut runs = Vec::new();
        for item in data["workflow_runs"]
            .as_array()
            .ok_or_else(unreadable)?
            .iter()
            .take(30)
        {
            let run = Run::read(repo, item)?;
            if filter.matches(&run) {
                runs.push(run)
            }
        }
        Ok((runs, answer.next_page.is_some()))
    }

    /// A write has no automatic retry. A lost answer need not mean the
    /// dispatch failed.
    async fn workflow_post(
        &self,
        repo: &Repository,
        path: &str,
        body: Option<Value>,
        priority: Priority,
    ) -> Result<ApiAnswer, ForgeError> {
        let answer = self
            .call(
                ApiRequest::send(repo.host()?, Method::POST, &repo.path(path), body)
                    .priority(priority),
            )
            .await?;
        if !(200..300).contains(&answer.status) {
            return Err(ForgeError::new(
                ForgeErrorKind::UnsupportedHostFeature,
                format!(
                    "GitHub refused the workflow request (HTTP {})",
                    answer.status
                ),
            ));
        }
        Ok(answer)
    }

    pub(crate) async fn dispatch_workflow(
        &self,
        repo: &Repository,
        workflow: &str,
        git_ref: &str,
        inputs: Option<Value>,
        priority: Priority,
    ) -> Result<Option<u64>, ForgeError> {
        let workflow = workflow_segment(workflow)?;
        let mut body = json!({"ref":git_ref,"return_run_details":true});
        if let Some(inputs) = inputs {
            body["inputs"] = inputs;
        }
        let answer = self
            .workflow_post(
                repo,
                &format!("workflows/{workflow}/dispatches"),
                Some(body),
                priority,
            )
            .await?;
        // Older hosts acknowledge dispatch with an empty 204. Never guess the
        // run by looking up what happened to start most recently.
        Ok(answer
            .json::<Value>()
            .ok()
            .and_then(|v| v["workflow_run_id"].as_u64())
            .filter(|n| *n > 0))
    }

    pub(crate) async fn rerun_workflow(
        &self,
        repo: &Repository,
        id: u64,
        all: bool,
        priority: Priority,
    ) -> Result<(), ForgeError> {
        let action = if all { "rerun" } else { "rerun-failed-jobs" };
        self.workflow_post(repo, &format!("runs/{id}/{action}"), None, priority)
            .await?;
        Ok(())
    }
}
