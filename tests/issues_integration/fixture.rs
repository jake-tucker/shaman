//! GitHub Issues over a fake GitHub: a Forge reaching the fake in place of
//! `github.com`, reading its token from an environment the test fixes; Git
//! Repositories whose remotes the test names; and what the fake answers of
//! each GraphQL document, told apart by its operation's name.

use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use shaman::{
    forge::{Forge, ForgeAccess, ForgeTimings},
    issues::{IssueTrackers, WorkspaceRepository, github::GitHubIssues},
    protocol::{
        ForgeHostConfig, ForgeSettings, IssueRef, IssueScopeRef, IssueTrackerKind, WorkspaceId,
    },
    server::ServerClock,
};

use crate::support::fake_github::{FakeGithub, FakeResponse, Flavor, GraphqlRequest};

/// Timings of milliseconds, but for how long what was learnt is remembered,
/// which a test moves past on a manual clock.
pub fn quick() -> ForgeTimings {
    ForgeTimings {
        request_timeout: Duration::from_secs(5),
        long_request_timeout: Duration::from_secs(5),
        gh_timeout: Duration::from_secs(5),
        secret_store_timeout: Duration::from_millis(200),
        ..ForgeTimings::default()
    }
}

/// A `gh` that is not installed.
pub fn missing_gh() -> std::path::PathBuf {
    std::env::temp_dir()
        .join("shaman-issues-tests-no-gh")
        .join("gh")
}

/// GitHub Issues on a fake `github.com`, and the Forge Settings it reads.
pub struct Fixture {
    pub fake: FakeGithub,
    pub issues: GitHubIssues,
    pub clock: ServerClock,
    pub settings: Arc<Mutex<ForgeSettings>>,
    _data: tempfile::TempDir,
}

impl Fixture {
    pub async fn new() -> Self {
        Self::on_clock(ServerClock::default()).await
    }

    pub async fn on_clock(clock: ServerClock) -> Self {
        let fake = FakeGithub::start(Flavor::DotCom).await;
        let access = ForgeAccess::default()
            .for_loopback_fixtures()
            .with_origin("api.github.com", fake.origin())
            .with_environment([("GH_TOKEN", "ghp_token")])
            .with_gh_program(missing_gh())
            .with_timings(quick());
        let data = tempfile::tempdir().expect("a data directory");
        let settings = Arc::new(Mutex::new(ForgeSettings::default()));
        let read = Arc::clone(&settings);
        let forge = Forge::new(access, clock.clone(), data.path(), move || {
            read.lock().unwrap().clone()
        });
        let issues = GitHubIssues::new(forge.clone(), clock.clone());
        Self {
            fake,
            issues,
            clock,
            settings,
            _data: data,
        }
    }

    /// Has the Settings say `config` of `host`.
    pub fn configure(&self, host: &str, config: ForgeHostConfig) {
        self.settings
            .lock()
            .unwrap()
            .hosts
            .insert(host.to_owned(), config);
    }

    /// The trackers of a Server whose Workspaces are `repositories`.
    pub fn trackers(&self, repositories: Vec<WorkspaceRepository>) -> IssueTrackers {
        IssueTrackers::new(
            vec![Arc::new(self.issues.clone())],
            self.clock.clone(),
            move || repositories.clone(),
        )
    }
}

/// A Git Repository in `directory`, its remotes named `remotes`, as the
/// Workspace `id`.
pub fn repository(directory: &Path, id: &str, remotes: &[(&str, &str)]) -> WorkspaceRepository {
    std::fs::create_dir_all(directory).unwrap();
    git(directory, &["init", "--quiet"]);
    for (name, url) in remotes {
        git(directory, &["remote", "add", name, url]);
    }
    WorkspaceRepository {
        workspace_id: WorkspaceId(id.to_owned()),
        metadata_directory: directory.join(".git"),
    }
}

fn git(directory: &Path, arguments: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .expect("git runs");
    assert!(status.success(), "git {arguments:?}");
}

/// The Issue Scope `owner/name` on `github.com`.
pub fn scope(name: &str) -> IssueScopeRef {
    IssueScopeRef {
        tracker: IssueTrackerKind::GitHub,
        host: "github.com".into(),
        site: String::new(),
        scope: name.into(),
        connection_id: None,
    }
}

/// Issue `number` of `owner/name` on `github.com`.
pub fn issue(name: &str, number: u64) -> IssueRef {
    scope(name).issue(number.to_string())
}

/// Whether `request` is the GraphQL operation `operation`.
pub fn is(request: &GraphqlRequest, operation: &str) -> bool {
    request.query.contains(&format!("query {operation}("))
        || request.query.contains(&format!("mutation {operation}("))
}

/// The value of the variable a field's argument `argument` names, as an
/// aliased batch renames it.
pub fn argument<'a>(
    field: &crate::support::fake_github::GraphqlField,
    variables: &'a Value,
    argument: &str,
) -> &'a Value {
    let variable = field
        .arguments
        .split(&format!("{argument}: $"))
        .nth(1)
        .and_then(|rest| {
            rest.split(|character: char| !(character.is_alphanumeric() || character == '_'))
                .next()
        })
        .unwrap_or_default();
    &variables[variable]
}

/// An issue as GitHub's GraphQL answers a listing's node or a detail's.
pub fn issue_node(repository: &str, number: u64, state: &str, reason: Option<&str>) -> Value {
    json!({
        "__typename": "Issue",
        "id": format!("I_{number}"),
        "number": number,
        "title": format!("Issue {number}"),
        "body": format!("The body of issue {number}."),
        "state": state,
        "stateReason": reason,
        "url": format!("https://github.com/{repository}/issues/{number}"),
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": format!("2026-01-01T00:00:{:02}Z", number % 60),
        "locked": false,
        "viewerCanUpdate": true,
        "viewerCanReact": true,
        "viewerDidAuthor": false,
        "author": { "login": "octocat", "id": "U_1", "avatarUrl": "https://avatars.example/1" },
        "repository": { "nameWithOwner": repository },
        "reactionGroups": [
            { "content": "THUMBS_UP", "viewerHasReacted": true, "reactors": { "totalCount": 2 } },
            { "content": "EYES", "viewerHasReacted": false, "reactors": { "totalCount": 0 } },
        ],
        "labels": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        "assignees": { "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": [] },
        "closedByPullRequestsReferences": {
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [],
        },
        "comments": {
            "totalCount": 0,
            "pageInfo": { "hasPreviousPage": false, "startCursor": null },
            "nodes": [],
        },
        "timelineItems": { "nodes": [] },
    })
}

/// GraphQL's answer of whether a number is an issue's: one of `repository`.
pub fn kind_answer(repository: &str, number: u64) -> FakeResponse {
    FakeResponse::graphql_data(json!({ "repository": { "issueOrPullRequest": {
        "__typename": "Issue",
        "id": format!("I_{number}"),
        "repository": { "nameWithOwner": repository },
    } } }))
}

/// GraphQL's answer of the issue `node` within its repository, as the
/// detail query reads it.
pub fn detail_answer(node: Value, permission: &str) -> FakeResponse {
    FakeResponse::graphql_data(json!({
        "repository": { "viewerPermission": permission, "issue": node },
    }))
}

/// A planning status as GitHub answers it, in a category of `key` standing
/// as `state`, closed for `reason`.
pub fn planning_status(name: &str, key: &str, state: &str, reason: Option<&str>) -> Value {
    json!({
        "id": format!("PS_{key}"),
        "name": name,
        "category": { "key": key, "state": state, "stateReason": reason },
    })
}

/// GraphQL's answer of `acme/widgets`' planning statuses, its issue standing
/// in `current`.
pub fn planning_answer(current: Value) -> FakeResponse {
    FakeResponse::graphql_data(json!({
        "repository": {
            "planningStatuses": { "nodes": [
                planning_status("Todo", "planned", "OPEN", None),
                planning_status("In progress", "started", "OPEN", None),
                planning_status("Done", "completed", "CLOSED", Some("COMPLETED")),
                planning_status("Duplicate", "duplicate", "CLOSED", Some("DUPLICATE")),
            ] },
            "issue": { "viewerCanSetStatus": true, "status": current },
        },
    }))
}
