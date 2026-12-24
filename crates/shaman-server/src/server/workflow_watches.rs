//! One observation of a workflow, for registration or a sweep of the shared
//! server-run watcher. Searches become pinned attempts before the next read.
use std::collections::HashMap;

use futures_util::{StreamExt as _, stream};

use super::pull_requests::{PullRequests, WatchRefusal};
use crate::{
    forge::{
        Forge, ForgeError, Priority,
        workflows::{Details, Run, Target},
    },
    protocol::{ForgeErrorKind, SessionId, SessionTimestamp},
    sessions::{SessionStore, WorkflowAnswer, WorkflowWatch},
};

enum Observation {
    Waiting,
    Found(Box<Details>),
    Matched(Box<Run>, ForgeError),
    Ambiguous(Vec<Run>),
}

async fn inspect(
    forge: &Forge,
    target: &Target,
    priority: Priority,
    until: Option<SessionTimestamp>,
) -> Result<Observation, ForgeError> {
    let (repo, run) = match target {
        Target::Run { repo, id, attempt } => {
            let run = forge
                .workflow_attempt(repo, *id, *attempt, priority)
                .await?;
            if attempt.is_some_and(|wanted| run.attempt < wanted) {
                return Ok(Observation::Waiting);
            }
            (repo, run)
        }
        Target::Search { repo, filter } => {
            let mut runs = forge.workflow_runs(repo, filter, priority).await?;
            // A final look on expiry includes runs that came and went between
            // sweeps, but a later run must not turn a single match ambiguous.
            if let Some(until) = until {
                let limit = forge.on_the_hosts_clock(&repo.host()?, until);
                runs.retain(|run| run.created_at <= limit);
            }
            if filter.head_sha.is_some() && runs.len() > 1 {
                return Ok(Observation::Ambiguous(runs));
            }
            let Some(first) = runs.pop() else {
                return Ok(Observation::Waiting);
            };
            (repo, first)
        }
    };
    // The run itself establishes identity and completion. Missing jobs can
    // neither extend a finished attempt nor send us back to searching.
    Ok(
        match forge.workflow_details(repo, run.clone(), priority).await {
            Ok(details) => Observation::Found(Box::new(details)),
            Err(_) if run.completed() => Observation::Found(Box::new(Details {
                run,
                jobs: vec![],
                approvals: vec![],
            })),
            Err(error) => Observation::Matched(Box::new(run), error),
        },
    )
}

impl PullRequests {
    pub(crate) async fn watch_workflow(
        &self,
        session: SessionId,
        mut target: Target,
        timeout_seconds: Option<u64>,
        priority: Priority,
        peer: Option<&str>,
    ) -> Result<WorkflowAnswer, WatchRefusal> {
        self.sessions
            .refuse_work_past_ceiling(session, peer, None)
            .map_err(WatchRefusal::PastCeiling)?;
        self.sessions
            .may_hold_links(session)
            .map_err(crate::sessions::PullRequestLinkError::HoldsNone)?;
        let now = self.forge.workflow_now();
        let deadline = SessionTimestamp(
            now.0
                .saturating_add(timeout_seconds.unwrap_or(15 * 60).saturating_mul(1000)),
        );
        if let Target::Search { repo, filter } = &mut target
            && filter.branch.is_some()
            && filter.head_sha.is_none()
        {
            let host = repo.host().map_err(WatchRefusal::Forge)?;
            filter.created_after = Some(self.forge.on_the_hosts_clock(&host, now));
        }
        let mut watch = WorkflowWatch::new(target, deadline);
        match inspect(&self.forge, &watch.target, priority, None)
            .await
            .map_err(WatchRefusal::Forge)?
        {
            Observation::Found(details) if details.run.completed() => {
                return Ok(WorkflowAnswer {
                    completed: Some(*details),
                    ..Default::default()
                });
            }
            Observation::Found(details) => watch.baseline(&details),
            Observation::Matched(run, _) => watch.pin(&run),
            Observation::Ambiguous(candidates) => {
                return Ok(WorkflowAnswer {
                    candidates,
                    ..Default::default()
                });
            }
            Observation::Waiting => {}
        }
        let summary = self.sessions.begin_workflow_watch(session, watch, peer)?;
        Ok(WorkflowAnswer {
            watch: Some(summary),
            ..Default::default()
        })
    }
}

pub(super) async fn poll(
    forge: &Forge,
    sessions: &SessionStore,
    now: SessionTimestamp,
    expired_only: bool,
) {
    let mut groups =
        HashMap::<(Target, Option<SessionTimestamp>), Vec<(SessionId, WorkflowWatch)>>::new();
    for (session, watch) in sessions.watched_workflows() {
        let expired = watch.deadline.filter(|at| *at <= now);
        if !expired_only || expired.is_some() {
            groups
                .entry((watch.target.clone(), expired))
                .or_default()
                .push((session, watch));
        }
    }
    let mut found = HashMap::<SessionId, Vec<WorkflowWatch>>::new();
    let mut reads = stream::iter(groups)
        .map(|((target, until), group)| async move {
            let observation = inspect(forge, &target, Priority::Background, until).await;
            (group, observation)
        })
        .buffer_unordered(4);
    while let Some((group, observation)) = reads.next().await {
        for (session, mut watch) in group {
            let expired = watch.deadline.is_some_and(|at| now >= at);
            match &observation {
                Ok(Observation::Found(details)) => watch.observe(details),
                Ok(Observation::Matched(run, error)) => {
                    watch.pin(run);
                    read_failed(&mut watch, error);
                }
                Ok(Observation::Ambiguous(runs)) => {
                    let mut candidates = format!(
                        "{} runs matched. Choose a run by URL or narrow the search by event.",
                        runs.len()
                    );
                    for run in runs.iter().take(10) {
                        candidates.push_str(&format!(
                            "\n{} · {} · {} · attempt {} · {} · {}",
                            run.name,
                            run.event,
                            run.branch.as_deref().unwrap_or("detached"),
                            run.attempt,
                            run.conclusion.as_deref().unwrap_or(&run.status),
                            run.url,
                        ));
                    }
                    watch.stop_with(&candidates);
                }
                _ if expired => watch.stop_with("Timed out waiting for a matching workflow run."),
                Err(error) => read_failed(&mut watch, error),
                _ => watch.reset_refusals(),
            }
            found.entry(session).or_default().push(watch);
        }
    }
    for (session, findings) in found {
        sessions.land_workflows(session, findings);
    }
}

fn read_failed(watch: &mut WorkflowWatch, error: &ForgeError) {
    match error.kind {
        ForgeErrorKind::RateLimited { .. } => {}
        ForgeErrorKind::UpstreamUnavailable | ForgeErrorKind::Unknown => watch.reset_refusals(),
        _ => watch.refused(super::pull_request_watches::READ_FAILURES),
    }
}
