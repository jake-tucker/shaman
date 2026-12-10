//! `read_pull_request`, `list_pull_requests` and `read_ci_logs`: what a Forge
//! says of pull requests, read here or, for a Sidekick, by a Remote with its
//! own sign-in, and told within bounds whoever read it.

use serde_json::{Value, json};

use super::{
    Asked, ForgeServices,
    telling::{self, CHECK_LOG, MOST_LISTED, PULL_REQUEST},
};
use crate::{
    broker::tools::{BrokerTools, ToolRefusal, origins},
    forge::{
        Priority,
        ci::{LOG_CHARS, MOST_TAIL_LINES},
        pull_request_reading::{BODY_BYTES, DIFF_BYTES},
    },
    protocol::{
        Outlook, PULL_REQUEST_CI_LOGS_PATH, PULL_REQUEST_LIST_PATH, PULL_REQUEST_READ_PATH,
        PullRequestCiLogs, PullRequestCiLogsRequest, PullRequestListRequest, PullRequestListState,
        PullRequestListing, PullRequestReading, PullRequestSection, ReadPullRequestRequest,
    },
    server::Within,
    sessions::ForgeStand,
};

/// What every call through the Broker asks a host as: an Agent, which may
/// spend what is kept for people but waits out a pause (ADR-0109).
pub(super) const AGENT: Priority = Priority::Broker;

impl Asked<'_> {
    /// The Server the call reaches: this one, but where a Sidekick names
    /// another.
    pub(super) fn origin(&self) -> Result<Outlook, ToolRefusal> {
        if self.call.profile.is_sidekick() {
            origins::origin(self.tool.into(), &self.call.arguments)
        } else {
            Ok(Outlook::Local)
        }
    }
}

/// Where what the Agent of the Session `stand` is of leaves unsaid is read
/// from: nowhere for a Sidekick, which works on no Workspace of its own.
pub(super) fn within(stand: Option<&ForgeStand>) -> Within<'_> {
    stand.map_or_else(Within::default, |stand| Within {
        workspace: Some(&stand.workspace),
        directory: Some(&stand.directory),
    })
}

impl BrokerTools {
    /// How the calling Session stands, where its Agent works on a Workspace
    /// of its own: none for a Sidekick.
    pub(super) fn own_stand(&self, asked: &Asked<'_>) -> Result<Option<ForgeStand>, ToolRefusal> {
        if asked.call.profile.is_sidekick() {
            return Ok(None);
        }
        self.sessions
            .forge_stand(asked.call.caller.session_id())
            .map(Some)
            .ok_or_else(|| ToolRefusal::new("Shaman could not tell which session is calling."))
    }

    pub(super) async fn read_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let include = given
            .chosen(
                "include",
                &["body", "checks", "threads", "comments", "diff"],
            )?
            .into_iter()
            .map(|named| match named {
                "body" => PullRequestSection::Body,
                "checks" => PullRequestSection::Checks,
                "threads" => PullRequestSection::Threads,
                "comments" => PullRequestSection::Comments,
                _ => PullRequestSection::Diff,
            })
            .collect::<Vec<_>>();
        let request = ReadPullRequestRequest {
            target: given.target()?,
            include,
            include_resolved: given.flag("include_resolved")?.unwrap_or_default(),
            cursor: given.reference("cursor")?,
        };
        if request.cursor.is_some() && !request.include.is_empty() {
            return Err(ToolRefusal::new(
                "read_pull_request's `cursor` goes on with the part it was given for, so leave \
                 `include` out beside it.",
            ));
        }
        let reading = match asked.origin()? {
            Outlook::Remote(remote) => self
                .operations
                .ask_forge_at(&remote, PULL_REQUEST_READ_PATH, &request)
                .await
                .map_err(telling::remote_refusal)?,
            Outlook::Local => {
                let stand = self.own_stand(asked)?;
                services
                    .pull_requests
                    .read(&request, within(stand.as_ref()), AGENT)
                    .await
                    .map_err(telling::pull_request_refusal)?
            }
        };
        Ok(told_reading(&reading, request.cursor.is_some()))
    }

    pub(super) async fn list_pull_requests(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let state = match given.choice("state", &["open", "closed", "merged", "all"])? {
            None | Some("open") => PullRequestListState::Open,
            Some("closed") => PullRequestListState::Closed,
            Some("merged") => PullRequestListState::Merged,
            Some(_) => PullRequestListState::All,
        };
        let request = PullRequestListRequest {
            target: given.target()?,
            state,
            text: given.line("text", 200)?.unwrap_or_default(),
            author: given.line("author", 100)?,
            labels: given.names("labels")?,
            head: given.branch("head")?,
            base: given.branch("base")?,
            page_size: given
                .whole("limit", 1, 50)?
                .and_then(|limit| u32::try_from(limit).ok()),
            cursor: given.reference("cursor")?,
        };
        let listing: PullRequestListing = match asked.origin()? {
            Outlook::Remote(remote) => self
                .operations
                .ask_forge_at(&remote, PULL_REQUEST_LIST_PATH, &request)
                .await
                .map_err(telling::remote_refusal)?,
            Outlook::Local => {
                let stand = self.own_stand(asked)?;
                services
                    .pull_requests
                    .list(&request, within(stand.as_ref()), AGENT)
                    .await
                    .map_err(telling::pull_request_refusal)?
            }
        };
        let mut told = json!({
            "note": telling::note(PULL_REQUEST, "on GitHub"),
            "host": telling::name(&listing.host),
            "repository": telling::name(&listing.repository),
            "pull_requests": listing
                .pull_requests
                .iter()
                .take(MOST_LISTED)
                .map(|listed| {
                    let mut told = json!({
                        "number": listed.pull_request.number,
                        "url": listed.pull_request.normalized().map(|named| named.page()),
                    });
                    telling::standing(&mut told, &listed.snapshot);
                    told
                })
                .collect::<Vec<_>>(),
        });
        telling::with(&mut told, "next_cursor", listing.next_cursor);
        Ok(told)
    }

    pub(super) async fn read_ci_logs(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let request = PullRequestCiLogsRequest {
            target: given.target()?,
            check: given.line("check", 300)?,
            tail_lines: given
                .whole("tail_lines", 1, u64::from(MOST_TAIL_LINES))?
                .and_then(|lines| u32::try_from(lines).ok()),
        };
        let logs: PullRequestCiLogs = match asked.origin()? {
            Outlook::Remote(remote) => self
                .operations
                .ask_forge_at(&remote, PULL_REQUEST_CI_LOGS_PATH, &request)
                .await
                .map_err(telling::remote_refusal)?,
            Outlook::Local => {
                let stand = self.own_stand(asked)?;
                services
                    .pull_requests
                    .ci_logs(&request, within(stand.as_ref()), AGENT)
                    .await
                    .map_err(telling::pull_request_refusal)?
            }
        };
        let mut told = telling::pull_request(&logs.pull_request);
        told["head_sha"] = json!(telling::name(&logs.head_sha));
        if logs.checks.is_empty() {
            told["checks"] = json!([]);
            told["detail"] = json!("No check of the pull request's head commit has failed.");
            return Ok(told);
        }
        told["note"] = json!(telling::note(CHECK_LOG, "by the checks' own programs, or"));
        told["checks"] = logs
            .checks
            .iter()
            .take(MOST_LISTED)
            .map(|check| {
                let mut told = json!({ "name": telling::their_name(CHECK_LOG, &check.name) });
                telling::with(
                    &mut told,
                    "url",
                    check.url.as_deref().and_then(telling::link),
                );
                telling::with(
                    &mut told,
                    "detail",
                    check.detail.as_deref().map(telling::name),
                );
                let mut cut = false;
                if let Some(log) = &check.log {
                    let (quoted, longer) = telling::quoted(CHECK_LOG, log, LOG_CHARS * 4);
                    told["log"] = json!(quoted);
                    cut = longer;
                }
                telling::marked(&mut told, "truncated", cut || check.truncated);
                told
            })
            .collect();
        if logs.omitted > 0 {
            told["omitted"] = json!(logs.omitted);
        }
        Ok(told)
    }
}

/// `reading`, as an Agent is told it: of what follows a cursor, that alone.
fn told_reading(reading: &PullRequestReading, goes_on: bool) -> Value {
    let mut told = telling::pull_request(&reading.pull_request);
    told["note"] = json!(telling::note(PULL_REQUEST, "on GitHub"));
    told["head_sha"] = json!(telling::name(&reading.head_sha));
    if !goes_on {
        telling::standing(&mut told, &reading.snapshot);
        telling::with(&mut told, "behind_by", reading.behind_by);
        told["auto_merge_enabled"] = json!(reading.auto_merge_enabled);
        told["checks"] = json!({
            "passed": reading.checks.passed,
            "pending": reading.checks.pending,
            "failed": reading.checks.failed,
        });
        telling::marked(&mut told["checks"], "incomplete", reading.checks.incomplete);
        told["unresolved_threads"] = json!(reading.unresolved_threads);
        telling::marked(
            &mut told,
            "unresolved_threads_truncated",
            reading.unresolved_threads_truncated,
        );
    }
    if let Some(body) = &reading.body {
        let (text, cut) = telling::quoted(PULL_REQUEST, &body.text, BODY_BYTES);
        told["body"] = json!(text);
        telling::marked(&mut told, "body_truncated", cut || body.truncated);
    }
    if let Some(checks) = &reading.check_runs {
        told["check_runs"] = checks
            .iter()
            .take(MOST_LISTED)
            .map(|check| {
                let mut told = json!({
                    "name": telling::their_name(PULL_REQUEST, &check.name),
                    "status": telling::word(&check.state),
                });
                telling::marked(&mut told, "required", check.required);
                telling::with(
                    &mut told,
                    "url",
                    check.url.as_deref().and_then(telling::link),
                );
                told
            })
            .collect();
        telling::marked(
            &mut told,
            "check_runs_truncated",
            checks.len() > MOST_LISTED,
        );
    }
    if let Some(threads) = &reading.threads {
        told["threads"] = threads
            .iter()
            .take(MOST_LISTED)
            .map(telling::thread)
            .collect();
    }
    if let Some(comments) = &reading.comments {
        told["comments"] = comments
            .iter()
            .take(MOST_LISTED)
            .map(telling::remark)
            .collect();
    }
    telling::with(
        &mut told,
        "conversation_cursor",
        reading.conversation_cursor.clone(),
    );
    if let Some(diff) = &reading.diff {
        let (text, cut) = telling::quoted(PULL_REQUEST, &diff.text, DIFF_BYTES);
        told["diff"] = json!(text);
        telling::marked(&mut told, "diff_truncated", cut || diff.truncated);
    }
    telling::with(&mut told, "diff_cursor", reading.diff_cursor.clone());
    told
}
