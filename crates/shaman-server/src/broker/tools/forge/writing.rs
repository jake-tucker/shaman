//! The Tools that change pull requests on a Forge (ADR-0112).
//!
//! Each reads the pull request it is to change first, as its host has it
//! now, and refuses one in no repository of the caller's own Workspace,
//! whatever named it. Whether the caller may change anything at all is then
//! asked again, just before the host is: a Setting or a posture changed since
//! the call began holds it. What a host was asked to do is seen through on a
//! task of its own, so a call given up on still learns what it came to.

use std::{future::Future, time::Duration};

use serde_json::{Value, json};

use super::{
    Asked, ForgeServices,
    arguments::{Arguments, MOST_NAMES, NAME_CHARS, TITLE_CHARS},
    reading::{AGENT, within},
    telling::{self, PULL_REQUEST},
};
use crate::{
    broker::tools::{BrokerTools, ToolCall, ToolProgress, ToolRefusal},
    forge::{
        Forge,
        ci::CiRefusal,
        pull_request_writes::{
            LineComment, MergeMethod, PullRequestEdit, Verdict, WriteRefusal, Writing,
        },
    },
    protocol::{GitActionError, GitActionErrorKind, PullRequestRef, PullRequestState},
    server::{AgentPullRequest, ForAgent, PullRequestRefusal},
    sessions::{AgentClosing, ForgeStand},
};

/// The longest a file's path may be.
const PATH_CHARS: usize = 4096;
/// How long a push may take, its hooks included, in seconds: what its
/// progress is told out of.
const PUSH_SECONDS: f64 = 300.0;

/// Has `work` seen through to its end whatever becomes of who asked for it.
pub(super) async fn seen_through<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T, ToolRefusal> {
    tokio::spawn(work).await.map_err(|_| {
        ToolRefusal::new(
            "Shaman stopped partway, so it may have been done all the same; read how it stands \
             before asking again.",
        )
    })
}

/// The comments on lines `comments` lists.
fn line_comments(given: Arguments<'_>) -> Result<Vec<LineComment>, ToolRefusal> {
    const TAKES: [&str; 5] = ["path", "line", "start_line", "side", "body"];
    given
        .objects("comments", MOST_NAMES)?
        .into_iter()
        .map(|comment| {
            let must = || {
                given.refused(
                    "comments",
                    "a list of objects, each with `path`, a file's path from the repository's \
                     root; `line`, a whole number; `body`; and perhaps `start_line` and `side`, \
                     new or old",
                )
            };
            if comment.keys().any(|key| !TAKES.contains(&key.as_str())) {
                return Err(must());
            }
            let comment = given.of_one(comment);
            let line = |name: &str, most: u64| comment.whole(name, 1, most).map_err(|_| must());
            let path = comment
                .line("path", PATH_CHARS)?
                .filter(|path| is_repository_path(path))
                .ok_or_else(must)?;
            let body = comment.words("body")?.ok_or_else(must)?;
            let on_removed = comment
                .choice("side", &["new", "old"])
                .map_err(|_| must())?
                == Some("old");
            let end = line("line", u64::from(u32::MAX))?.ok_or_else(must)?;
            let start_line = line("start_line", end)?.filter(|start| *start < end);
            Ok(LineComment {
                path,
                line: end,
                start_line,
                on_removed,
                body,
            })
        })
        .collect()
}

/// Whether `path` is a file's within a repository, as its Forge spells one.
fn is_repository_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= PATH_CHARS
        && !path.starts_with('/')
        && !path.contains('\\')
        && shaman_text::legible::is_legible_line(path)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// Labels `pull_request`, just opened.
async fn label(
    forge: &Forge,
    pull_request: &PullRequestRef,
    labels: &[String],
) -> Result<(), WriteRefusal> {
    let writing = forge.pull_request_to_write(pull_request, AGENT).await?;
    forge.add_labels(&writing, labels).await
}

/// How a merge or a close an Agent asked for came out.
struct Closed {
    outcome: Result<(), WriteRefusal>,
    /// Whether it is closed or merged, as far as could be learnt.
    closed: bool,
}

/// Has `forge` merge or close the pull request of `writing` by `change`, the
/// Agent's Session taking up before that it is its own doing and after
/// whether it was done. Where its host took the change and did not answer,
/// it is read; and where that cannot be either, it is held to be done, since
/// an Agent woken by its own merge would act on it again.
async fn close_by(
    forge: Forge,
    writing: Writing,
    closing: AgentClosing,
    change: impl Future<Output = Result<(), WriteRefusal>>,
) -> Closed {
    let outcome = change.await;
    let closed = match &outcome {
        Ok(()) => true,
        Err(WriteRefusal::Unknown(_)) => {
            match forge
                .pull_request_to_write(&writing.pull_request, AGENT)
                .await
            {
                Ok(now) => now.state != PullRequestState::Open,
                Err(_) => true,
            }
        }
        Err(_) => false,
    };
    if closed {
        closing.done();
    }
    Closed { outcome, closed }
}

impl BrokerTools {
    /// The pull request a call is to change, as its host has it now, where
    /// its caller's own Workspace's repositories hold it: nothing is changed
    /// yet.
    async fn own_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<(ForgeStand, Writing), ToolRefusal> {
        self.may_write(asked, false).await?;
        let stand = self
            .own_stand(asked)?
            .ok_or_else(|| ToolRefusal::new("A sidekick changes nothing on GitHub itself."))?;
        let target = asked.given.target()?;
        let pull_request = services
            .pull_requests
            .target(&target, within(Some(&stand)), AGENT)
            .await
            .map_err(telling::pull_request_refusal)?;
        let writing = services
            .pull_requests
            .forge()
            .pull_request_to_write(&pull_request, AGENT)
            .await
            .map_err(|error| telling::forge_refusal(&error))?;
        services
            .pull_requests
            .refuse_foreign(&stand, &pull_request, &writing.pull_request, AGENT)
            .await
            .map_err(|foreign| {
                if let Some(moved) = foreign.moved {
                    return ToolRefusal::new(format!(
                        "{} changed nothing: {}.",
                        asked.tool.name(),
                        moved.to_agent()
                    ));
                }
                ToolRefusal::new(format!(
                    "{} is none of your own workspace's repositories, so its pull requests are \
                     read-only to you; {} changed nothing. Tell the user what you would have \
                     changed, or have a subagent of that workspace do it.",
                    writing.pull_request.repository,
                    asked.tool.name()
                ))
            })?;
        Ok((stand, writing))
    }

    /// Runs `work`, telling whoever called that it goes on while it does.
    async fn while_telling<T>(
        &self,
        call: &ToolCall,
        doing: &str,
        work: impl Future<Output = T>,
    ) -> T {
        let Some(report) = &call.progress else {
            return work.await;
        };
        let every = self.wait.progress_every.max(Duration::from_millis(1));
        let began = tokio::time::Instant::now();
        let said = || {
            report(ToolProgress {
                progress: (began.elapsed().as_secs_f64()).min(PUSH_SECONDS),
                total: PUSH_SECONDS,
                message: doing.to_owned(),
            })
        };
        tokio::pin!(work);
        // Told at once, so that the answer streams from here and a harness
        // keeps its window open however long a hook takes.
        said().await;
        loop {
            tokio::select! {
                done = &mut work => return done,
                () = tokio::time::sleep(every) => said().await,
            }
        }
    }

    pub(super) async fn create_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let title = given
            .line("title", TITLE_CHARS)?
            .ok_or_else(|| given.needs("title", "what the pull request does, on one line"))?;
        let body = given
            .text("body")?
            .ok_or_else(|| given.needs("body", "what the pull request changes, and why"))?;
        let base = given.branch("base")?;
        let draft = given.flag("draft")?.unwrap_or_default();
        let labels = given.names("labels")?;
        let expected_head = given.commit("expected_head_sha")?;
        self.may_write(asked, false).await?;
        let stand = self
            .own_stand(asked)?
            .ok_or_else(|| ToolRefusal::new("A sidekick opens no pull request itself."))?;
        let subagent = asked.call.profile.forge().subagent;
        let (tool, caller) = (asked.tool, asked.call.caller);
        let this = self.clone();
        // Given up on with this call, until its host is asked for it.
        let action = services
            .git_actions
            .open_for_agent(
                ForAgent {
                    workspace: stand.workspace,
                    // A push may take minutes: whoever it is for may have
                    // changed their mind since.
                    may_still: Box::new(move || {
                        let this = this.clone();
                        Box::pin(async move {
                            this.may_still(tool, caller, false)
                                .await
                                .map_err(|refusal| refusal.to_string())?;
                            this.sessions
                                .forge_stand(caller.session_id())
                                .ok_or_else(|| "your session is held here no more".to_owned())
                        })
                    }),
                },
                AgentPullRequest {
                    directory: stand.directory,
                    session: (!subagent).then(|| caller.session_id()),
                    title,
                    body,
                    base,
                    draft,
                    expected_head,
                },
            )
            .await
            .map_err(|error| telling::git_action_refusal(&error, None, ""))?;
        let ended = action.ended();
        let forge = services.pull_requests.forge().clone();
        let (outcome, wrote, labelled) = self
            .while_telling(
                asked.call,
                "Pushing the branch and opening its pull request; its repository's hooks may take \
                 a while",
                seen_through(async move {
                    let (outcome, wrote) = ended.await;
                    let labelled = match &outcome.pr {
                        Some(opened) if !opened.already_open && !labels.is_empty() => {
                            label(&forge, &opened.pull_request, &labels).await
                        }
                        _ => Ok(()),
                    };
                    (outcome, wrote, labelled)
                }),
            )
            .await?;
        drop(action);
        let Some(opened) = &outcome.pr else {
            let error = outcome.error.clone().unwrap_or_else(|| {
                GitActionError::new(
                    GitActionErrorKind::GitFailed,
                    "the action ended without saying what it came to",
                )
            });
            return Err(telling::git_action_refusal(&error, Some(&outcome), &wrote));
        };
        let mut told = telling::pull_request(&opened.pull_request);
        told["created"] = json!(!opened.already_open);
        let mut notes = Vec::new();
        if opened.already_open {
            notes.push(
                "The branch has this open pull request already, and it holds your commits. Its \
                 title and description were left as they were; change them with \
                 update_pull_request."
                    .to_owned(),
            );
        }
        if let Err(refusal) = labelled {
            notes.push(format!(
                "It was opened, but not labelled: {}",
                telling::write_refusal(refusal)
            ));
        }
        if !subagent && !opened.linked {
            notes.push("It could not be linked to your session.".to_owned());
        }
        if !notes.is_empty() {
            told["note"] = json!(notes.join(" "));
        }
        told["next"] = json!(if subagent {
            "Give this URL in your report, so that the session you work for can link or watch it."
        } else {
            "To follow its checks, comments and reviews, start one watch with watch_pull_request \
             and end your turn. Use watch_workflow_run only for a specific run."
        });
        Ok(told)
    }

    pub(super) async fn update_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let edit = PullRequestEdit {
            title: given.line("title", TITLE_CHARS)?,
            body: given.text("body")?,
            base: given.branch("base")?,
            open: given
                .choice("state", &["open", "closed"])?
                .map(|state| state == "open"),
            draft: given.flag("draft")?,
            add_labels: given.names("add_labels")?,
            remove_labels: given.names("remove_labels")?,
        };
        if edit == PullRequestEdit::default() {
            return Err(ToolRefusal::new(
                "update_pull_request needs something to change: a title, body, base, state, \
                 draft, add_labels or remove_labels.",
            ));
        }
        let (_, writing) = self.own_pull_request(services, asked).await?;
        self.may_write(asked, false).await?;
        let pull_requests = services.pull_requests.clone();
        let forge = pull_requests.forge().clone();
        let pull_request = writing.pull_request.clone();
        let closes = edit.open == Some(false) && writing.state == PullRequestState::Open;
        let closing = closes.then(|| {
            self.sessions
                .agent_closes_pull_request(asked.call.caller.session_id(), &pull_request)
        });
        let (done, refusal) = seen_through(async move {
            let mut done = Vec::new();
            let edits = edit.title.is_some()
                || edit.body.is_some()
                || edit.base.is_some()
                || edit.open.is_some();
            if edits {
                let change = forge.edit_pull_request(&writing, &edit);
                let outcome = match closing {
                    Some(closing) => {
                        let closed =
                            close_by(forge.clone(), writing.clone(), closing, change).await;
                        // Seen to be closed however the host answered.
                        match closed.outcome {
                            Err(WriteRefusal::Unknown(_)) if closed.closed => Ok(()),
                            outcome => outcome,
                        }
                    }
                    None => change.await,
                };
                if let Err(refusal) = outcome {
                    return (done, Some(refusal));
                }
                for (field, given) in [
                    ("title", edit.title.is_some()),
                    ("body", edit.body.is_some()),
                    ("base", edit.base.is_some()),
                    ("state", edit.open.is_some()),
                ] {
                    if given {
                        done.push(field);
                    }
                }
            }
            if !edit.add_labels.is_empty() {
                if let Err(refusal) = forge.add_labels(&writing, &edit.add_labels).await {
                    return (done, Some(refusal));
                }
                done.push("add_labels");
            }
            for label in &edit.remove_labels {
                if let Err(refusal) = forge.remove_label(&writing, label).await {
                    return (done, Some(refusal));
                }
            }
            if !edit.remove_labels.is_empty() {
                done.push("remove_labels");
            }
            if let Some(draft) = edit.draft {
                if draft != writing.is_draft
                    && let Err(refusal) = forge.set_draft(&writing, draft).await
                {
                    return (done, Some(refusal));
                }
                done.push("draft");
            }
            (done, None)
        })
        .await?;
        if refusal.is_none() || !done.is_empty() {
            pull_requests.changed_behind(pull_request.clone());
        }
        if let Some(refusal) = refusal {
            let refusal = telling::write_refusal(refusal);
            return Err(if done.is_empty() {
                refusal
            } else {
                ToolRefusal::new(format!(
                    "Changed {}, and then stopped: {refusal}",
                    done.join(", ")
                ))
            });
        }
        let mut told = telling::pull_request(&pull_request);
        told["changed"] = json!(done);
        Ok(told)
    }

    pub(super) async fn respond_to_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let body = given.words("body")?;
        let thread = given.line("thread_id", NAME_CHARS)?;
        let resolved = given.flag("resolved")?;
        if thread.is_none() && resolved.is_some() {
            return Err(given.needs("thread_id", "the thread to resolve, or to open again"));
        }
        if body.is_none() && resolved.is_none() {
            return Err(given.needs("body", "what to say"));
        }
        let (_, writing) = self.own_pull_request(services, asked).await?;
        let forge = services.pull_requests.forge().clone();
        if let Some(thread) = &thread {
            forge
                .guard_thread(&writing, thread)
                .await
                .map_err(telling::write_refusal)?;
        }
        self.may_write(asked, false).await?;
        let mut told = telling::pull_request(&writing.pull_request);
        let (posted, settled) = seen_through(async move {
            let posted = match (&body, &thread) {
                (None, _) => Ok(None),
                (Some(body), Some(thread)) => forge
                    .reply_in_thread(&writing, thread, body)
                    .await
                    .map(Some),
                (Some(body), None) => forge
                    .comment_on_pull_request(&writing, body)
                    .await
                    .map(Some),
            };
            let settled = match (&posted, resolved, &thread) {
                (Ok(_), Some(resolved), Some(thread)) => Some(
                    forge
                        .resolve_thread(&writing, thread, resolved)
                        .await
                        .map(|()| resolved),
                ),
                _ => None,
            };
            (posted, settled)
        })
        .await?;
        let posted = posted.map_err(telling::write_refusal)?;
        told["posted"] = json!(posted.is_some());
        telling::with(
            &mut told,
            "comment_url",
            posted.flatten().as_deref().and_then(telling::link),
        );
        match settled {
            None => {}
            Some(Ok(resolved)) => told["resolved"] = json!(resolved),
            Some(Err(refusal)) if told["posted"] == json!(true) => {
                told["note"] = json!(format!(
                    "Your reply was posted, but the thread was left as it was: {}",
                    telling::write_refusal(refusal)
                ));
            }
            Some(Err(refusal)) => return Err(telling::write_refusal(refusal)),
        }
        Ok(told)
    }

    pub(super) async fn review_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        // Every verdict is read, so one withheld is refused for what it is.
        let verdict = match given.choice("verdict", &["comment", "request_changes", "approve"])? {
            Some("approve") => Verdict::Approve,
            Some("request_changes") => Verdict::RequestChanges,
            Some(_) => Verdict::Comment,
            None => return Err(given.needs("verdict", "comment, request_changes or approve")),
        };
        let approves = verdict == Verdict::Approve;
        self.may_write(asked, approves).await?;
        let body = given.words("body")?;
        let comments = line_comments(given)?;
        let expected = given.commit("expected_head_sha")?;
        if approves && expected.is_none() {
            return Err(given.needs(
                "expected_head_sha",
                "the commit you read and approve, whole, as read_pull_request gives it",
            ));
        }
        if verdict == Verdict::RequestChanges && body.is_none() {
            return Err(given.needs("body", "which changes you request"));
        }
        if verdict == Verdict::Comment && body.is_none() && comments.is_empty() {
            return Err(given.needs("body", "what the review says, or `comments`"));
        }
        let (_, writing) = self.own_pull_request(services, asked).await?;
        still_at(&writing, expected.as_deref())?;
        self.may_write(asked, approves).await?;
        let forge = services.pull_requests.forge().clone();
        let mut told = telling::pull_request(&writing.pull_request);
        told["head_sha"] = json!(writing.head_sha);
        let pull_request = writing.pull_request.clone();
        let url = seen_through(async move {
            forge
                .review_pull_request(&writing, verdict, body.as_deref(), &comments)
                .await
        })
        .await?
        .map_err(telling::write_refusal)?;
        services.pull_requests.changed_behind(pull_request);
        told["reviewed"] = json!(true);
        telling::with(
            &mut told,
            "review_url",
            url.as_deref().and_then(telling::link),
        );
        Ok(told)
    }

    pub(super) async fn merge_pull_request(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let given = asked.given;
        let expected = given.commit("expected_head_sha")?.ok_or_else(|| {
            given.needs(
                "expected_head_sha",
                "the commit you read and merge, whole, as read_pull_request gives it",
            )
        })?;
        let method = given
            .choice("method", &["merge", "squash", "rebase"])?
            .and_then(|named| {
                MergeMethod::ALL
                    .into_iter()
                    .find(|method| method.name() == named)
            });
        let auto = given.flag("auto")?.unwrap_or_default();
        let title = given.line("commit_title", TITLE_CHARS)?;
        let message = given.text("commit_message")?;
        self.may_write(asked, true).await?;
        let (_, writing) = self.own_pull_request(services, asked).await?;
        match writing.state {
            PullRequestState::Merged => {
                return Err(ToolRefusal::new("The pull request is merged already."));
            }
            PullRequestState::Closed => {
                return Err(ToolRefusal::new(
                    "The pull request is closed; open it again before merging it.",
                ));
            }
            PullRequestState::Open | PullRequestState::Unknown => {}
        }
        still_at(&writing, Some(&expected))?;
        let method = writing
            .merge_method(method)
            .map_err(telling::write_refusal)?;
        self.may_write(asked, true).await?;
        let forge = services.pull_requests.forge().clone();
        let pull_request = writing.pull_request.clone();
        let mut told = telling::pull_request(&pull_request);
        told["head_sha"] = json!(writing.head_sha);
        told["method"] = json!(method.name());
        if auto {
            seen_through(async move {
                forge
                    .merge_once_ready(&writing, method, title.as_deref(), message.as_deref())
                    .await
            })
            .await?
            .map_err(telling::write_refusal)?;
            services.pull_requests.changed_behind(pull_request);
            told["merged"] = json!(false);
            told["auto_merge_enabled"] = json!(true);
            told["next"] = json!(
                "GitHub merges it once it may be. To hear when, call watch_pull_request with \
                 `until` merged and end your turn."
            );
            return Ok(told);
        }
        // Said before the host is asked, so whichever look finds it merged
        // first wakes no one to hear of it.
        let closing = self
            .sessions
            .agent_closes_pull_request(asked.call.caller.session_id(), &pull_request);
        let closed = seen_through(async move {
            let change =
                forge.merge_pull_request(&writing, method, title.as_deref(), message.as_deref());
            close_by(forge.clone(), writing.clone(), closing, change).await
        })
        .await?;
        if closed.closed {
            services.pull_requests.changed_behind(pull_request);
        }
        match closed.outcome {
            Err(refusal) if !closed.closed || !matches!(refusal, WriteRefusal::Unknown(_)) => {
                return Err(telling::write_refusal(refusal));
            }
            Err(refusal) => {
                told["merged"] = Value::Null;
                told["note"] = json!(telling::write_refusal(refusal).to_string());
            }
            Ok(()) => told["merged"] = json!(true),
        }
        Ok(told)
    }

    pub(super) async fn rerun_ci_checks(
        &self,
        services: &ForgeServices,
        asked: &Asked<'_>,
    ) -> Result<Value, ToolRefusal> {
        let names = asked.given.names("checks")?;
        let (_, writing) = self.own_pull_request(services, asked).await?;
        let pull_requests = services.pull_requests.clone();
        let forge = pull_requests.forge().clone();
        let pull_request = writing.pull_request.clone();
        let (read, _) = forge
            .looked_at(&pull_request, "", AGENT)
            .await
            .map_err(|error| telling::forge_refusal(&error))?;
        self.may_write(asked, false).await?;
        let sessions = self.sessions.clone();
        let watched = pull_request.clone();
        let rerun = seen_through(async move {
            let host = crate::forge::pr_watch::reads::host_of(&watched)?;
            let rerun = forge
                .rerun_checks(&host, &watched.repository, &read, &names, AGENT)
                .await?;
            forge.forget_pull_request(&watched);
            if !rerun.started.is_empty() {
                sessions.checks_run_again(&watched);
            }
            Ok::<_, CiRefusal>(rerun)
        })
        .await?
        .map_err(|refusal| telling::pull_request_refusal(PullRequestRefusal::from(refusal)))?;
        let mut told = telling::pull_request(&pull_request);
        told["started"] = rerun
            .started
            .iter()
            .map(|check| telling::their_name(PULL_REQUEST, check))
            .collect();
        told["note"] = json!(telling::note(PULL_REQUEST, "on GitHub"));
        if !rerun.refused.is_empty() {
            told["not_started"] = rerun
                .refused
                .iter()
                .map(|(check, why)| {
                    json!({
                        "check": telling::their_name(PULL_REQUEST, check),
                        "why": telling::their_name(PULL_REQUEST, why),
                    })
                })
                .collect();
        }
        if !rerun.started.is_empty() {
            told["next"] = json!(if asked.call.profile.forge().subagent {
                "They take minutes: say in your report that they run again rather than waiting."
            } else {
                "They take minutes: call watch_pull_request and end your turn rather than asking \
                 again how they stand."
            });
        }
        Ok(told)
    }
}

/// Refuses a change of a pull request whose head is no longer at `expected`.
fn still_at(writing: &Writing, expected: Option<&str>) -> Result<(), ToolRefusal> {
    match expected {
        Some(expected) if !writing.head_sha.eq_ignore_ascii_case(expected) => {
            Err(ToolRefusal::new(format!(
                "The pull request was pushed to since you read it: its head is {} now, not \
                 {expected}, so nothing was done. Read what changed before asking again.",
                writing.head_sha
            )))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::tools::forge::ForgeTool;

    /// A comment on a line is held to all a comment anywhere is.
    #[test]
    fn a_comment_on_a_line_is_held_to_what_any_text_is() {
        let read = |comment: Value| {
            let given = json!({ "comments": [comment] });
            let given = given.as_object().unwrap();
            line_comments(Arguments::for_tests(ForgeTool::ReviewPullRequest, given))
        };
        let comment = |changed: Value| {
            let mut comment = json!({ "path": "src/lib.rs", "line": 3, "body": "One\n\ttwo" });
            let changed = changed.as_object().unwrap().clone();
            comment.as_object_mut().unwrap().extend(changed);
            comment
        };
        let whole = json!({ "start_line": 2, "side": "old" });
        assert_eq!(
            read(comment(whole)).unwrap(),
            [LineComment {
                path: "src/lib.rs".to_owned(),
                line: 3,
                start_line: Some(2),
                on_removed: true,
                body: "One\n\ttwo".to_owned(),
            }]
        );
        for refused in [
            json!({ "body": "\u{1b}[31mred" }),
            json!({ "body": "\u{0}" }),
            json!({ "body": "  " }),
            json!({ "body": "x".repeat(super::super::arguments::TEXT_CHARS + 1) }),
            json!({ "path": "../x" }),
            json!({ "path": "a\u{202e}b" }),
            json!({ "line": 0 }),
            json!({ "start_line": 4 }),
            json!({ "side": "left" }),
            json!({ "extra": 1 }),
        ] {
            assert!(read(comment(refused.clone())).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_comments_path_stays_within_the_repository() {
        for path in ["src/lib.rs", "a b/c-d.md", "é.txt"] {
            assert!(is_repository_path(path), "{path}");
        }
        for path in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "a\\b",
            "a\nb",
            ".",
        ] {
            assert!(!is_repository_path(path), "{path}");
        }
    }
}
