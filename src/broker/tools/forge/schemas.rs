//! What each Forge Tool says of itself to each caller, and the arguments it
//! takes of one: the only list of them there is, since a call giving any
//! other is refused by it ([`super::taken`]).

use serde_json::{Map, Value, json};

use super::{
    ForgeTool,
    arguments::{MOST_NAMES, TEXT_CHARS, TITLE_CHARS},
};
use crate::{
    broker::{BrokerProfile, tools::origins},
    forge::ci::{MOST_TAIL_LINES, TAIL_LINES},
};

/// What follows every description of a Tool that has a Forge asked.
const RATE: &str = "It spends the user's GitHub rate limit: a refusal naming when to ask again \
     means nothing more is answered until then.";

/// The most pull requests linked at once.
pub(super) const MOST_LINKED: usize = 50;

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn flag(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn names(description: &str) -> Value {
    json!({
        "type": "array", "items": { "type": "string" }, "maxItems": MOST_NAMES,
        "description": description,
    })
}

fn choice(choices: &[&str], description: &str) -> Value {
    json!({ "type": "string", "enum": choices, "description": description })
}

type Properties = Map<String, Value>;

fn properties<const N: usize>(named: [(&str, Value); N]) -> Properties {
    named
        .into_iter()
        .map(|(name, schema)| (name.to_owned(), schema))
        .collect()
}

/// What names a pull request, as `profile`'s caller may name one.
fn target(profile: BrokerProfile) -> Properties {
    let unsaid = if profile.is_sidekick() {
        "where `url` is left out"
    } else {
        "where `url` is left out; left out too, the pull request of the branch your session has \
         checked out"
    };
    let whose = if profile.is_sidekick() {
        "The repository as owner/name"
    } else {
        "The repository as owner/name; your own workspace's unless given"
    };
    properties([
        (
            "url",
            string("The pull request's page, such as https://github.com/owner/name/pull/12."),
        ),
        (
            "number",
            json!({
                "type": "integer", "minimum": 1,
                "description": format!("Its number in the repository, {unsaid}."),
            }),
        ),
        ("repository", string(&format!("{whose}, beside `number`."))),
        (
            "host",
            string(
                "The GitHub host the repository is on; github.com, or your workspace's, unless given.",
            ),
        ),
    ])
}

/// What names a pull request among those a session `holds`, which alone it can
/// let go of.
fn held_target(holds: &str) -> Properties {
    properties([
        (
            "url",
            string("The pull request's page, such as https://github.com/owner/name/pull/12."),
        ),
        (
            "number",
            json!({
                "type": "integer", "minimum": 1,
                "description": format!(
                    "Its number, where `url` is left out; left out too, the only one the session \
                     {holds}."
                ),
            }),
        ),
        (
            "repository",
            string("Its repository as owner/name, where the session links several of that number."),
        ),
        ("host", string("The GitHub host that repository is on.")),
    ])
}

/// What names an issue, as `profile`'s caller may name one.
fn issue(profile: BrokerProfile) -> Properties {
    let scope = if profile.is_sidekick() {
        "The repository holding it as owner/name, beside `key`."
    } else {
        "The repository holding it as owner/name, beside `key`; your own workspace's unless given."
    };
    properties([
        (
            "url",
            string("The issue's page, such as https://github.com/owner/name/issues/12."),
        ),
        (
            "key",
            string("Its key, such as 12 or #12, where `url` is left out."),
        ),
        ("scope", string(scope)),
    ])
}

/// Where else a caller may read: another Workspace, and for a Sidekick
/// another server.
fn elsewhere(tool: ForgeTool, profile: BrokerProfile) -> Properties {
    let mut elsewhere = Properties::new();
    if profile.reaches_directories() {
        elsewhere.insert(
            "workspace_id".to_owned(),
            string(
                "A workspace's id, as list_workspaces gives it, whose repository to read of in \
                 place of your own.",
            ),
        );
    }
    if profile.is_sidekick() {
        elsewhere.insert(
            "origin".to_owned(),
            match tool {
                ForgeTool::ListIssues => origins::origins_property("issues"),
                _ => origins::remote_property(
                    "whose own GitHub sign-in and workspaces to read through",
                ),
            },
        );
    }
    elsewhere
}

/// Which Session a Sidekick's link Tool is of.
fn session(profile: BrokerProfile) -> Properties {
    if !profile.is_sidekick() {
        return Properties::new();
    }
    properties([
        (
            "session_id",
            string(
                "The session whose links these are, as list_sessions gives it: never a \
                 subagent's, nor a sidekick's own.",
            ),
        ),
        ("origin", origins::origin_property()),
    ])
}

fn workflow_repository(profile: BrokerProfile, reads: bool) -> Properties {
    let mut properties = properties([
        (
            "repository",
            string("GitHub repository as owner/name. Defaults to the workspace's repository."),
        ),
        (
            "host",
            string("GitHub host, defaulting to the workspace's host or github.com."),
        ),
    ]);
    if reads && profile.reaches_directories() {
        properties.insert(
            "workspace_id".to_owned(),
            string("A workspace on the chosen server as list_workspaces names it."),
        );
    }
    if reads && profile.is_sidekick() {
        properties.insert(
            "origin".to_owned(),
            origins::remote_property("whose GitHub sign-in and workspaces to read through"),
        );
    }
    properties
}

fn workflow_name() -> Value {
    string("Workflow file name such as release.yml or a numeric workflow ID from list_workflows.")
}

fn workflow_filters() -> Properties {
    properties([
        ("workflow", workflow_name()),
        ("branch", string("Branch name on the host.")),
        ("head_sha", string("Full commit SHA.")),
        (
            "event",
            string("Trigger, such as push, schedule or workflow_dispatch."),
        ),
    ])
}

fn run_target() -> Properties {
    properties([
        (
            "url",
            string("GitHub Actions run URL, including /attempts/N to select an attempt."),
        ),
        (
            "run_id",
            json!({"type":"integer","minimum":1,"description":"Run ID in the repository, when omitting the URL."}),
        ),
        (
            "attempt",
            json!({"type":"integer","minimum":1,"description":"Attempt number. Defaults to the latest attempt."}),
        ),
    ])
}

fn head_sha(when: &str) -> Value {
    string(&format!(
        "The head_sha read_pull_request answered with, whole: {when}. It is refused where the \
         pull request was pushed to since, so nothing you have not read is let through."
    ))
}

pub(super) fn input_schema(tool: ForgeTool, profile: BrokerProfile) -> Value {
    let mut properties = match tool {
        ForgeTool::DispatchWorkflow => joined([
            workflow_repository(profile, false),
            properties([
                ("workflow", workflow_name()),
                ("ref", string("Branch or tag on which to run the workflow.")),
                (
                    "inputs",
                    json!({"type":"object","maxProperties":25,"description":"Workflow inputs. Leave credentials in GitHub secrets."}),
                ),
            ]),
        ]),
        ForgeTool::RerunWorkflowRun => joined([
            workflow_repository(profile, false),
            run_target(),
            properties([(
                "jobs",
                choice(
                    &["failed", "all"],
                    "Rerun failed jobs by default, or all jobs.",
                ),
            )]),
        ]),
        ForgeTool::ListWatches => Properties::new(),
        ForgeTool::UnwatchWorkflowRun => properties([(
            "watch_id",
            string("The watch ID from watch_workflow_run or list_watches."),
        )]),
        ForgeTool::WatchWorkflowRun => joined([
            workflow_repository(profile, false),
            run_target(),
            workflow_filters(),
            properties([(
                "timeout_seconds",
                json!({"type":"integer","minimum":1,"description":"Seconds to wait for a run or attempt to appear. Defaults to 900 and no longer applies once matched."}),
            )]),
        ]),
        ForgeTool::ListWorkflows => workflow_repository(profile, true),
        ForgeTool::ListWorkflowRuns => joined([
            workflow_repository(profile, true),
            workflow_filters(),
            properties([
                (
                    "status",
                    string("Run status or conclusion, such as in_progress or failure."),
                ),
                (
                    "page",
                    json!({"type":"integer","minimum":1,"description":"Page number from next_page."}),
                ),
            ]),
        ]),
        ForgeTool::ReadWorkflowRun => joined([workflow_repository(profile, true), run_target()]),
        ForgeTool::ReadWorkflowLogs => joined([
            workflow_repository(profile, true),
            run_target(),
            properties([
                (
                    "job_id",
                    json!({"type":"integer","minimum":1,"description":"A job ID from read_workflow_run. Omit for up to five failed jobs."}),
                ),
                (
                    "tail_lines",
                    json!({"type":"integer","minimum":1,"maximum":MOST_TAIL_LINES,"description":format!("Lines per job, default {TAIL_LINES}.")}),
                ),
            ]),
        ]),
        ForgeTool::ReadPullRequest => joined([
            target(profile),
            properties([
                (
                    "include",
                    json!({
                        "type": "array",
                        "items": {
                            "type": "string",
                            "enum": ["body", "checks", "threads", "comments", "diff"],
                        },
                        "description": "The parts to read beside the summary: only those you \
                            need. `threads` are the reviews' unresolved threads, `comments` \
                            everything else said.",
                    }),
                ),
                (
                    "include_resolved",
                    flag("Whether `threads` holds resolved ones too; false unless given."),
                ),
                (
                    "cursor",
                    string(
                        "A `conversation_cursor` or `diff_cursor` an earlier answer gave, to read \
                         on in that part alone; name the same pull request beside it.",
                    ),
                ),
            ]),
            elsewhere(tool, profile),
        ]),
        ForgeTool::ListPullRequests => joined([
            properties([
                (
                    "repository",
                    string(if profile.is_sidekick() {
                        "The repository as owner/name; or give `workspace_id`."
                    } else {
                        "The repository as owner/name; your own workspace's unless given."
                    }),
                ),
                ("host", string("The GitHub host it is on.")),
                (
                    "state",
                    choice(
                        &["open", "closed", "merged", "all"],
                        "Which to list: open unless given.",
                    ),
                ),
                (
                    "author",
                    string("Only those opened by this login; @me for the user's own."),
                ),
                (
                    "labels",
                    names("Only those carrying every one of these labels."),
                ),
                ("head", string("Only those whose head is this branch.")),
                ("base", string("Only those to merge into this branch.")),
                ("text", string("Words to find in them.")),
                (
                    "limit",
                    json!({
                        "type": "integer", "minimum": 1, "maximum": 50,
                        "description": "How many at most: 20 unless given.",
                    }),
                ),
                (
                    "cursor",
                    string("The `next_cursor` an earlier answer gave, with all else alike."),
                ),
            ]),
            elsewhere(tool, profile),
        ]),
        ForgeTool::ReadCiLogs => joined([
            target(profile),
            properties([
                (
                    "check",
                    string(
                        "The one check to read, by its name as read_pull_request gives it; left \
                         out, those that failed, five at most.",
                    ),
                ),
                (
                    "tail_lines",
                    json!({
                        "type": "integer", "minimum": 1, "maximum": MOST_TAIL_LINES,
                        "description": format!(
                            "How many lines back from each log's end: {TAIL_LINES} unless given."
                        ),
                    }),
                ),
            ]),
            elsewhere(tool, profile),
        ]),
        ForgeTool::CreatePullRequest => properties([
            (
                "title",
                json!({
                    "type": "string", "maxLength": TITLE_CHARS,
                    "description": "Its title, on one line.",
                }),
            ),
            (
                "body",
                json!({
                    "type": "string", "maxLength": TEXT_CHARS,
                    "description": "Its description, in Markdown.",
                }),
            ),
            (
                "base",
                string("The branch to merge into: the repository's default unless given."),
            ),
            (
                "draft",
                flag("Whether to open it as a draft; false unless given."),
            ),
            (
                "expected_head_sha",
                string(
                    "The whole commit SHA your branch stands at: refused, with nothing pushed, \
                     where somebody else working there has moved it since.",
                ),
            ),
            ("labels", names("Labels to put on it.")),
        ]),
        ForgeTool::UpdatePullRequest => joined([
            target(profile),
            properties([
                ("title", string("A new title.")),
                (
                    "body",
                    string("A new description, replacing the whole of the old."),
                ),
                ("base", string("Another branch to merge into.")),
                (
                    "state",
                    choice(&["open", "closed"], "Close it unmerged, or open it again."),
                ),
                (
                    "draft",
                    flag("True to make it a draft, false to mark it ready for review."),
                ),
                ("add_labels", names("Labels to add.")),
                ("remove_labels", names("Labels to take off.")),
            ]),
        ]),
        ForgeTool::RespondToPullRequest => joined([
            target(profile),
            properties([
                (
                    "body",
                    string("What to say, in Markdown; may be left out only beside `resolved`."),
                ),
                (
                    "thread_id",
                    string(
                        "The review thread to reply in, as read_pull_request gives it; left out, \
                         a comment on the pull request itself.",
                    ),
                ),
                (
                    "resolved",
                    flag("With `thread_id`: true to resolve the thread, false to open it again."),
                ),
            ]),
        ]),
        ForgeTool::ReviewPullRequest => {
            let approves = profile.forge().may_approve();
            let verdicts: &[&str] = if approves {
                &["comment", "request_changes", "approve"]
            } else {
                &["comment", "request_changes"]
            };
            joined([
                target(profile),
                properties([
                    ("verdict", choice(verdicts, "What the review decides.")),
                    (
                        "body",
                        string("What the review says; required to request changes."),
                    ),
                    (
                        "comments",
                        json!({
                            "type": "array", "maxItems": MOST_NAMES,
                            "items": {
                                "type": "object",
                                "properties": {
                                    "path": string("The file, from the repository's root."),
                                    "line": {
                                        "type": "integer", "minimum": 1,
                                        "description": "The line it is on, or the last of them.",
                                    },
                                    "start_line": {
                                        "type": "integer", "minimum": 1,
                                        "description": "The first line, where it is on several.",
                                    },
                                    "side": choice(
                                        &["new", "old"],
                                        "Whether `line` counts the file as changed, the default, \
                                         or as it was.",
                                    ),
                                    "body": string("What to say there."),
                                },
                                "required": ["path", "line", "body"],
                                "additionalProperties": false,
                            },
                            "description": "Comments on lines of the diff.",
                        }),
                    ),
                    (
                        "expected_head_sha",
                        head_sha(if approves {
                            "required to approve"
                        } else {
                            "the commit you read"
                        }),
                    ),
                ]),
            ])
        }
        ForgeTool::MergePullRequest => joined([
            target(profile),
            properties([
                ("expected_head_sha", head_sha("required")),
                (
                    "method",
                    choice(
                        &["merge", "squash", "rebase"],
                        "How to merge: as the repository prefers unless given.",
                    ),
                ),
                (
                    "auto",
                    flag(
                        "True to have GitHub merge it by itself once its requirements are met, or \
                         put it on the merge queue, rather than now.",
                    ),
                ),
                ("commit_title", string("The merge commit's title.")),
                ("commit_message", string("The merge commit's message.")),
            ]),
        ]),
        ForgeTool::RerunCiChecks => joined([
            target(profile),
            properties([(
                "checks",
                names(
                    "The checks to run again, by their names as read_pull_request gives them; \
                     left out, every one that failed.",
                ),
            )]),
        ]),
        ForgeTool::LinkPullRequest => joined([target(profile), session(profile)]),
        ForgeTool::UnlinkPullRequest => joined([held_target("links"), session(profile)]),
        ForgeTool::LinkPullRequests => joined([
            properties([(
                "urls",
                json!({
                    "type": "array", "items": { "type": "string" },
                    "minItems": 1, "maxItems": MOST_LINKED,
                    "description": "The pull requests' pages.",
                }),
            )]),
            session(profile),
        ]),
        ForgeTool::ListSessionPullRequests | ForgeTool::ListSessionIssues => session(profile),
        ForgeTool::WatchPullRequest => joined([
            target(profile),
            properties([(
                "until",
                choice(
                    &["checks", "merged"],
                    "How long your session counts as waiting on it: until its checks finish, the \
                     default, or until it is merged or closed. Either way you are told of what \
                     happens until it ends.",
                ),
            )]),
        ]),
        ForgeTool::UnwatchPullRequest => held_target("watches"),
        ForgeTool::ListIssues => joined([
            properties([
                ("text", string("Words to find in them.")),
                (
                    "state",
                    choice(
                        &["open", "closed", "all"],
                        "Which to list: open unless given.",
                    ),
                ),
                (
                    "labels",
                    names("Only those carrying every one of these labels."),
                ),
                (
                    "assignee",
                    string("Only those assigned to this login; @me for the user."),
                ),
                (
                    "author",
                    string("Only those opened by this login; @me for the user."),
                ),
                (
                    "limit",
                    json!({
                        "type": "integer", "minimum": 1, "maximum": 100,
                        "description": "How many of each repository at most: 30 unless given.",
                    }),
                ),
                (
                    "cursors",
                    json!({
                        "type": "object", "additionalProperties": { "type": "string" },
                        "description": "The `next_cursors` an earlier answer gave, whole, with \
                            all else alike.",
                    }),
                ),
            ]),
            elsewhere(tool, profile),
        ]),
        ForgeTool::ReadIssue => joined([
            issue(profile),
            properties([
                (
                    "include_timeline",
                    flag("Whether to read what else happened to it too; false unless given."),
                ),
                (
                    "relationship_cursors",
                    json!({
                        "type": "object", "additionalProperties": { "type": "string" },
                        "description": "Pass `relationship_cursors` back whole for the remaining relationships of this issue.",
                    }),
                ),
                (
                    "comments_cursor",
                    string(
                        "The `comments_cursor` an earlier answer gave, to read the comments \
                         before those and nothing else.",
                    ),
                ),
            ]),
            elsewhere(tool, profile),
        ]),
        ForgeTool::CreateIssue => joined([
            properties([
                (
                    "title",
                    json!({
                        "type": "string", "maxLength": TITLE_CHARS,
                        "description": "Its title, on one line.",
                    }),
                ),
                (
                    "body",
                    json!({
                        "type": "string", "maxLength": TEXT_CHARS,
                        "description": "Its description, in Markdown.",
                    }),
                ),
                (
                    "scope",
                    string(
                        "Which of your workspace's repositories to file it in, as owner/name: its \
                         upstream, or else its origin, unless given.",
                    ),
                ),
                ("labels", names("Labels to put on it.")),
                ("assignees", names("Logins to assign it to.")),
                (
                    "parent",
                    string(
                        "A parent issue to file this under as a child issue: an issue key in the \
                         same repository (12 or #12), owner/name#12, or its full issue URL.",
                    ),
                ),
                (
                    "before_sibling",
                    string(
                        "With `parent`: place this child issue directly before this sibling issue \
                         (key, owner/name#12, or URL). Mutually exclusive with `after_sibling` \
                         and `child_position`.",
                    ),
                ),
                (
                    "after_sibling",
                    string(
                        "With `parent`: place this child issue directly after this sibling issue \
                         (key, owner/name#12, or URL). Mutually exclusive with `before_sibling` \
                         and `child_position`.",
                    ),
                ),
                (
                    "child_position",
                    choice(
                        &["first", "last"],
                        "With `parent`: place this child issue first or last among the parent's \
                         children. Mutually exclusive with `before_sibling` and `after_sibling`.",
                    ),
                ),
                (
                    "blocked_by",
                    names(
                        "Issues that block this new issue: keys like 12 or #12, owner/name#12, or \
                         full issue URLs.",
                    ),
                ),
            ]),
            if profile.forge().subagent {
                Properties::new()
            } else {
                properties([(
                    "link",
                    flag("Whether your session links it; true unless given."),
                )])
            },
        ]),
        ForgeTool::UpdateIssue => joined([
            issue(profile),
            properties([
                ("title", string("A new title.")),
                (
                    "body",
                    string("A new description, replacing the whole of the old."),
                ),
                ("add_labels", names("Labels to add.")),
                ("remove_labels", names("Labels to take off.")),
                ("add_assignees", names("Logins to assign it to as well.")),
                (
                    "remove_assignees",
                    names("Logins to assign it to no longer."),
                ),
                (
                    "parent",
                    string(
                        "Set this issue's parent (key like 12 or #12, owner/name#12, or full \
                         issue URL). Refused if it already has another parent unless \
                         `replace_parent` is true. Mutually exclusive with `clear_parent`.",
                    ),
                ),
                (
                    "replace_parent",
                    flag(
                        "With `parent`: true to move this child issue off an existing different \
                         parent; false unless given.",
                    ),
                ),
                (
                    "clear_parent",
                    flag(
                        "True to remove this issue from its current parent. Mutually exclusive \
                         with `parent`, `replace_parent`, and child ordering.",
                    ),
                ),
                (
                    "before_sibling",
                    string(
                        "Place this child issue directly before this sibling under its parent \
                         (key, owner/name#12, or URL). Mutually exclusive with `after_sibling` \
                         and `child_position`.",
                    ),
                ),
                (
                    "after_sibling",
                    string(
                        "Place this child issue directly after this sibling under its parent \
                         (key, owner/name#12, or URL). Mutually exclusive with `before_sibling` \
                         and `child_position`.",
                    ),
                ),
                (
                    "child_position",
                    choice(
                        &["first", "last"],
                        "Move this child issue first or last among its parent's children. \
                         Mutually exclusive with `before_sibling` and `after_sibling`.",
                    ),
                ),
                (
                    "add_blocked_by",
                    names(
                        "Issues to add as blockers of this issue: keys like 12 or #12, \
                         owner/name#12, or full issue URLs.",
                    ),
                ),
                (
                    "remove_blocked_by",
                    names(
                        "Issues to remove from this issue's blockers: keys like 12 or #12, \
                         owner/name#12, or full issue URLs.",
                    ),
                ),
            ]),
        ]),
        ForgeTool::CommentOnIssue => joined([
            issue(profile),
            properties([("body", string("What to say, in Markdown."))]),
        ]),
        ForgeTool::SetIssueState => joined([
            issue(profile),
            properties([(
                "state",
                string("The state to move it to, by its name as read_issue's `states` give it."),
            )]),
        ]),
        ForgeTool::LinkIssue | ForgeTool::UnlinkIssue => joined([issue(profile), session(profile)]),
    };
    let mut required = match tool {
        ForgeTool::UnwatchWorkflowRun => vec!["watch_id"],
        ForgeTool::DispatchWorkflow => vec!["workflow", "ref"],
        ForgeTool::CreatePullRequest | ForgeTool::CreateIssue => vec!["title", "body"],
        ForgeTool::ReviewPullRequest => vec!["verdict"],
        ForgeTool::MergePullRequest => vec!["expected_head_sha"],
        ForgeTool::LinkPullRequests => vec!["urls"],
        ForgeTool::CommentOnIssue => vec!["body"],
        ForgeTool::SetIssueState => vec!["state"],
        _ => Vec::new(),
    };
    if properties.contains_key("session_id") {
        required.push("session_id");
    }
    let mut schema = json!({
        "type": "object",
        "properties": std::mem::take(&mut properties),
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn joined<const N: usize>(parts: [Properties; N]) -> Properties {
    parts.into_iter().flatten().collect()
}

pub(super) fn description(tool: ForgeTool, profile: BrokerProfile) -> String {
    let sidekick = profile.is_sidekick();
    let subagent = profile.forge().subagent;
    let said = match tool {
        ForgeTool::ListWatches => {
            "List your session's active pull request and workflow watches, including IDs and \
             last known status, without asking GitHub."
                .to_owned()
        }
        ForgeTool::WatchWorkflowRun => {
            "Watch a specific GitHub Actions run by URL or ID, or find one by workflow and \
             commit SHA or the next run by workflow and branch. Optionally narrow a search by \
             event. For a pull request's checks and comments use watch_pull_request once. \
             Never start a separate watch for every check. End your turn once waiting. Shaman \
             wakes you for job failures, approvals and completion."
                .to_owned()
        }
        ForgeTool::UnwatchWorkflowRun => {
            "Stop one workflow watch by watch ID. The GitHub run continues.".to_owned()
        }
        ForgeTool::DispatchWorkflow => {
            "Trigger a GitHub Actions workflow in your workspace only when authorized to run \
             it. Monitoring alone does not authorize dispatch. This can deploy or publish \
             software. No watch is started."
                .to_owned()
        }
        ForgeTool::RerunWorkflowRun => {
            "Retry failed jobs or the entire run only when authorized to retry. Read the logs \
             first. Monitoring alone does not authorize retry. No watch is started."
                .to_owned()
        }
        ForgeTool::ListWorkflowRuns => {
            "List GitHub Actions runs, newest first. Supply workflow, branch, head_sha, status \
             or event to narrow the list."
                .to_owned()
        }
        ForgeTool::ReadWorkflowRun => {
            "Read a GitHub Actions run, its jobs and any deployment approvals still needed. \
             Leave approvals to the user."
                .to_owned()
        }
        ForgeTool::ReadWorkflowLogs => {
            "Read log tails from one GitHub Actions run by job ID or for its failed jobs."
                .to_owned()
        }
        ForgeTool::ListWorkflows => {
            "List a repository's GitHub Actions workflows, with each ID, name, file path and \
             enabled state."
                .to_owned()
        }
        ForgeTool::ReadPullRequest => {
            "Read one pull request: by default only how it stands — \"title\", \"state\", \
             \"is_draft\", \"author\", \"head_branch\", \"base_branch\", \"head_sha\", \
             \"mergeability\", \"behind_by\", \"auto_merge_enabled\", \"checks\" as {\"passed\", \
             \"pending\", \"failed\"}, and \"unresolved_threads\" — and with `include` the parts \
             you name. What was said on it comes 32 KiB at a time, unresolved threads first: pass \
             \"conversation_cursor\" back as `cursor` for the rest, and \"diff_cursor\" for the \
             rest of a diff."
                .to_owned()
        }
        ForgeTool::ListPullRequests => {
            "List a repository's pull requests, those most lately changed first, as \
             {\"pull_requests\": [...], \"next_cursor\"}: each with its number, title, branches, \
             and how it stands."
                .to_owned()
        }
        ForgeTool::ReadCiLogs => {
            "Read the end of the logs of a pull request's failed checks, or of one check, as \
             {\"checks\": [{\"name\", \"url\", \"log\", \"truncated\", \"detail\"}]}. Where a log \
             has expired, or another service runs the check, \"log\" is what the check reported \
             of itself and \"detail\" says so."
                .to_owned()
        }
        ForgeTool::CreatePullRequest => {
            let after = if subagent {
                "It cannot be linked to your session: give its URL in your report."
            } else {
                "Your session links it. To follow its checks and comments, use watch_pull_request \
                 once. Reserve watch_workflow_run for a specific run."
            };
            format!(
                "Open a pull request from the branch your session has checked out, into your own \
                 workspace's repository, pushing the branch first where its commits are not \
                 there yet, and nothing is ever forced. Where the push would run a hook, it does so \
                 for five minutes at most if your session runs without a sandbox or asking; \
                 otherwise push the branch yourself first. Commit your work on a branch of its \
                 own first: the repository's default branch, or a protected one, is refused. A branch that has an open pull request already is \
                 answered with it, \"created\" false. {after}"
            )
        }
        ForgeTool::UpdatePullRequest => {
            "Change a pull request of your own workspace's repositories: its title, description, \
             base, labels, whether it is a draft, and whether it is open. Only what you give is \
             changed."
                .to_owned()
        }
        ForgeTool::RespondToPullRequest => {
            "Comment on a pull request of your own workspace's repositories, reply in one of its \
             review threads, or resolve one. It is posted in the user's name, for everyone to see."
                .to_owned()
        }
        ForgeTool::ReviewPullRequest => {
            let verdicts = if profile.forge().may_approve() {
                "a comment, a request for changes, or — with the `expected_head_sha` you read — \
                 an approval, with the verdict approve"
            } else {
                "a comment or a request for changes"
            };
            format!(
                "Review a pull request of your own workspace's repositories, in the user's name: \
                 {verdicts}, with comments on lines of the diff where you give them."
            )
        }
        ForgeTool::MergePullRequest => {
            "Merge a pull request of your own workspace's repositories, only where its head is \
             still the commit you read. Merge only where the user asked for it to be merged. You \
             are not woken to hear of a merge you make here."
                .to_owned()
        }
        ForgeTool::RerunCiChecks => {
            "Run a pull request's failed checks again, or the ones you name, where GitHub Actions \
             runs them, as {\"started\": [...], \"not_started\": [{\"check\", \"why\"}]}. Read \
             their logs first: run again only what failed for no fault of the change."
                .to_owned()
        }
        ForgeTool::LinkPullRequest if sidekick => {
            "Link a pull request to a session, so that whoever reads the session sees it."
                .to_owned()
        }
        ForgeTool::LinkPullRequest => {
            "Link a pull request to your session, so that whoever reads the session sees it: one \
             you work on that Shaman did not link by itself."
                .to_owned()
        }
        ForgeTool::LinkPullRequests => format!(
            "Link up to {MOST_LINKED} pull requests to {} at once, by their URLs, as {{\"linked\", \
             \"already_linked\", \"linked_count\", \"invalid_urls\"}}, each by its repository.",
            whose(sidekick)
        ),
        ForgeTool::UnlinkPullRequest => format!(
            "Take the link to a pull request from {}, and stop any watch of it. The pull request \
             itself is left as it is.",
            whose(sidekick)
        ),
        ForgeTool::ListSessionPullRequests => format!(
            "List the pull requests {} links, each as it last stood and with whether it is being \
             watched, without asking GitHub.",
            whose(sidekick)
        ),
        ForgeTool::WatchPullRequest => {
            "Use one watch per pull request for its checks, comments and reviews. Shaman links \
             the pull request to your session and wakes you for checks that fail or finish, new \
             comments, conflicts and merge. End your turn while waiting. You do not need to \
             poll or register again after a report."
                .to_owned()
        }
        ForgeTool::UnwatchPullRequest => {
            "Stop watching a pull request, which stays linked to your session.".to_owned()
        }
        ForgeTool::ListIssues => format!(
            "List the issues of {}, those most lately changed first, as {{\"issues\": [...], \
             \"next_cursors\", \"errors\"}}; \"errors\" names any repository that could not be \
             read, the rest standing. Each issue includes its parent and open_blocker_count. \
             A null count is unknown. Check parent_known when parent is null.{}",
            if sidekick {
                "every workspace, or of one"
            } else {
                "your workspace's repositories"
            },
            if sidekick {
                " Everywhere, \"unanswered\" names each remote that did not answer."
            } else {
                ""
            }
        ),
        ForgeTool::ReadIssue => {
            "Read one issue: its title, state, labels, assignees, description, the pull requests \
             it names, the states it may be moved to, its parent, children in tracker order with \
             assignees and open_blocker_count, blocked_by and blocking (including closed issues), \
             and its latest comments, oldest first. A null count is unknown. Check parent_known \
             when parent is null. Pass \
             relationship_cursors back for more relationships. Pass \
             \"comments_cursor\" back for the comments before them."
                .to_owned()
        }
        ForgeTool::CreateIssue => {
            let after = if subagent {
                " It cannot be linked to your session: give its URL in your report."
            } else {
                ""
            };
            format!(
                "File an issue in your own workspace's repositories, in the user's name, for \
                 everyone to see — optionally attaching a parent, sibling position, and blockers \
                 in the same call.{after}"
            )
        }
        ForgeTool::UpdateIssue => {
            "Change an issue of your own workspace's repositories: its title, description, labels, \
             assignees, parent, sibling order, and blockers, every other left as it is."
                .to_owned()
        }
        ForgeTool::CommentOnIssue => {
            "Comment on an issue of your own workspace's repositories, in the user's name, for \
             everyone to see."
                .to_owned()
        }
        ForgeTool::SetIssueState => {
            "Close an issue of your own workspace's repositories, open it again, or move it to \
             another of the states read_issue gives for it."
                .to_owned()
        }
        ForgeTool::LinkIssue => format!(
            "Link an issue to {}, so that whoever reads the session sees it.",
            whose(sidekick)
        ),
        ForgeTool::UnlinkIssue => format!(
            "Take the link to an issue from {}. The issue itself is left as it is.",
            whose(sidekick)
        ),
        ForgeTool::ListSessionIssues => format!(
            "List the issues {} links, without asking their tracker.",
            whose(sidekick)
        ),
    };
    if tool.is_open_world() {
        format!("{said} {RATE}")
    } else {
        said
    }
}

fn whose(sidekick: bool) -> &'static str {
    if sidekick {
        "a session"
    } else {
        "your session"
    }
}
