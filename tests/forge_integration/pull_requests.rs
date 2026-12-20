//! A Server's pull request routes against the fake GitHub and real Git: a
//! number resolved `upstream` first, which pull request a branch has kept
//! as long as its state says and announced as it changes, a branch merged
//! from where it stands counted as shipped, many pull requests read in one
//! batch, and a pull request checked out and a Session begun on it, whose
//! first Turn alone is told of it.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::{
    forge::ForgeAccess,
    protocol::{
        AgentId, AgentIdentity, AgentSelection, BranchPullRequestStatus, CreateSessionRequest,
        ExecutionDirectory, InitialPrompt, ModelId, PromptId, ProviderId, PullRequestCheckout,
        PullRequestState, PullRequestStatuses, ResolvedPullRequest, SessionCatalogChange,
        SessionError, SessionErrorCode, SessionSnapshot, WorkingTreeStatus,
    },
    server::{RunningServer, ServerClock, ServerConfig, ServerTimings},
    source_control::GitSourceControl,
};
use tokio::time::timeout;

use super::fixture::access_to;
use crate::support::{
    PROGRESS_DEADLINE,
    enabled_server::spawn_with_source_control,
    fake_github::{FakeGithub, FakeResponse, Flavor, GraphqlField},
    loopback_client, next_catalog_change_matching, open_catalog_stream,
    provider::ControlledProvider,
};

const UPSTREAM_URL: &str = "https://github.com/acme/widget.git";
/// Longer than any test waits for anything.
const NEVER: Duration = Duration::from_secs(60 * 60);
/// How long a Session's beginning waits here on what it is begun from.
const ISSUE_BUDGET: Duration = Duration::from_millis(1500);
const PULL_REQUEST_BUDGET: Duration = Duration::from_millis(1000);
const ORIGIN_URL: &str = "https://github.com/me/widget.git";

fn spelled(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn git(config: &Path, directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A clone of `origin` (me/widget) with `upstream` (acme/widget) beside it,
/// both reached by GitHub's URLs, and `upstream` keeping pull request 7 —
/// `fix`, one commit past `main` — as GitHub does.
struct Repositories {
    _temporary: tempfile::TempDir,
    config: PathBuf,
    main: PathBuf,
    /// Where pull request 7 is written, and the base repository it is
    /// published to.
    seed: PathBuf,
    upstream: PathBuf,
    /// The commit pull request 7's head stands at.
    head: String,
}

impl Repositories {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = shaman::paths::canonical(temporary.path()).unwrap();
        let config = root.join("gitconfig");
        let upstream = root.join("upstream.git");
        let origin = root.join("origin.git");
        let seed = root.join("seed");
        let main = root.join("main");
        crate::support::git_fixture::materialize_cached(
            "forge-pull-requests-repo-v1",
            &root,
            |staging| {
                let staging_root = crate::support::git_fixture::canonical_dir(staging);
                let staging_config = staging_root.join("gitconfig");
                let staging_upstream = staging_root.join("upstream.git");
                let staging_origin = staging_root.join("origin.git");
                let staging_seed = staging_root.join("seed");
                let staging_main = staging_root.join("main");
                let cfg_body = format!(
                    "[user]\n\tname = Shaman Test\n\temail = shaman@example.invalid\n\
                 [commit]\n\tgpgsign = false\n\
                 [init]\n\tdefaultBranch = main\n\
                 [url \"{}\"]\n\tinsteadOf = {UPSTREAM_URL}\n\
                 [url \"{}\"]\n\tinsteadOf = {ORIGIN_URL}\n",
                    spelled(&staging_upstream),
                    spelled(&staging_origin),
                );
                std::fs::write(&staging_config, cfg_body).unwrap();
                git(
                    &staging_config,
                    &staging_root,
                    &["init", "--quiet", "-b", "main", &spelled(&staging_seed)],
                );
                std::fs::write(staging_seed.join("README.md"), "widget\n").unwrap();
                git(&staging_config, &staging_seed, &["add", "README.md"]);
                git(
                    &staging_config,
                    &staging_seed,
                    &["commit", "--quiet", "-m", "begin"],
                );
                git(
                    &staging_config,
                    &staging_root,
                    &["init", "--quiet", "--bare", &spelled(&staging_upstream)],
                );
                git(
                    &staging_config,
                    &staging_seed,
                    &["push", "--quiet", &spelled(&staging_upstream), "main"],
                );
                crate::support::git_fixture::copy_dir_recursive(&staging_upstream, &staging_origin);
                git(
                    &staging_config,
                    &staging_seed,
                    &["switch", "--quiet", "-c", "fix"],
                );
                std::fs::write(staging_seed.join("fix.txt"), "fixed\n").unwrap();
                git(&staging_config, &staging_seed, &["add", "fix.txt"]);
                git(
                    &staging_config,
                    &staging_seed,
                    &["commit", "--quiet", "-m", "fix it"],
                );
                git(
                    &staging_config,
                    &staging_seed,
                    &["push", "--quiet", &spelled(&staging_upstream), "fix"],
                );
                git(
                    &staging_config,
                    &staging_seed,
                    &[
                        "push",
                        "--quiet",
                        &spelled(&staging_upstream),
                        "fix:refs/pull/7/head",
                    ],
                );
                let head = git(&staging_config, &staging_seed, &["rev-parse", "HEAD"]);
                std::fs::write(staging_root.join("head.txt"), format!("{head}\n")).unwrap();
                git(
                    &staging_config,
                    &staging_root,
                    &["clone", "--quiet", ORIGIN_URL, &spelled(&staging_main)],
                );
                git(
                    &staging_config,
                    &staging_main,
                    &["remote", "add", "upstream", UPSTREAM_URL],
                );
                let _ = std::fs::remove_file(&staging_config);
            },
        );
        let cfg_body = format!(
            "[user]\n\tname = Shaman Test\n\temail = shaman@example.invalid\n\
             [commit]\n\tgpgsign = false\n\
             [init]\n\tdefaultBranch = main\n\
             [url \"{}\"]\n\tinsteadOf = {UPSTREAM_URL}\n\
             [url \"{}\"]\n\tinsteadOf = {ORIGIN_URL}\n",
            spelled(&upstream),
            spelled(&origin),
        );
        std::fs::write(&config, cfg_body).unwrap();
        let head = std::fs::read_to_string(root.join("head.txt"))
            .unwrap()
            .trim()
            .to_owned();
        Self {
            _temporary: temporary,
            config,
            main,
            seed,
            upstream,
            head,
        }
    }

    fn git(&self, directory: &Path, args: &[&str]) -> String {
        git(&self.config, directory, args)
    }

    /// Commits `file` in `directory`.
    fn commit(&self, directory: &Path, file: &str) {
        std::fs::write(directory.join(file), "written\n").unwrap();
        self.git(directory, &["add", file]);
        self.git(directory, &["commit", "--quiet", "-m", file]);
    }
}

/// The Agent every Session here runs on.
fn identity() -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new("pull-requests"),
        selection: AgentSelection {
            provider: ProviderId::new("controlled"),
            model: ModelId::new("test"),
            options: vec![],
        },
    }
}

fn beginning(directory: &Path, text: &str) -> CreateSessionRequest {
    CreateSessionRequest {
        linked_issues: Vec::new(),
        linked_pull_requests: Vec::new(),
        preparation_id: None,
        agent_selection: None,
        execution_directory: ExecutionDirectory {
            path: directory.to_owned(),
        },
        prompt: InitialPrompt {
            id: PromptId::new(),
            text: text.to_owned(),
            references: Vec::new(),
            skill_invocations: Vec::new(),
            attachments: Vec::new(),
        },
        session_id: None,
        approval_posture: None,
    }
}

/// The Session `provider` was just asked to start, at work on its first
/// Turn.
async fn at_work(
    provider: &mut ControlledProvider,
) -> (
    crate::support::provider::ControlledProviderSession,
    crate::support::provider::TurnStart,
) {
    let mut session = timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("the Session asks its Provider to start")
        .succeed(identity());
    let turn = timeout(PROGRESS_DEADLINE, session.next_turn())
        .await
        .expect("the first Turn begins");
    (session, turn)
}

/// A pull request as GitHub's GraphQL answers it.
fn pull_request(
    repository: &str,
    number: u64,
    state: &str,
    head_sha: &str,
    head_owner: &str,
) -> Value {
    json!({
        "number": number,
        "url": format!("https://github.com/{repository}/pull/{number}"),
        "title": "Fix it",
        "body": "Fixes the widget.",
        "state": state,
        "isDraft": false,
        "headRefName": "fix",
        "baseRefName": "main",
        "headRefOid": head_sha,
        "additions": 1,
        "deletions": 0,
        "changedFiles": 1,
        "updatedAt": "2026-12-01T00:00:00Z",
        "mergeable": "MERGEABLE",
        "reviewDecision": "REVIEW_REQUIRED",
        "isCrossRepository": false,
        "maintainerCanModify": false,
        "author": {"login": "octo"},
        "headRepository": {"nameWithOwner": format!("{head_owner}/widget")},
        "headRepositoryOwner": {"login": head_owner},
        "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": "PENDING"}}}]}
    })
}

/// What a node of a batch asked: its repository, and its number or branch.
fn asked(field: &GraphqlField, variables: &Value) -> (String, Option<u64>, Option<String>) {
    let alias = field.key();
    let variable = |name: &str| variables.get(format!("{alias}_{name}"));
    let repository = format!(
        "{}/{}",
        variable("owner")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        variable("name").and_then(Value::as_str).unwrap_or_default()
    );
    (
        repository,
        variable("number").and_then(Value::as_u64),
        variable("branch")
            .and_then(Value::as_str)
            .map(str::to_owned),
    )
}

/// Access to a GitHub that takes every request at `silent` and answers none.
fn access_unanswered(silent: &tokio::net::TcpListener) -> ForgeAccess {
    ForgeAccess::default()
        .for_loopback_fixtures()
        .with_origin(
            "api.github.com",
            &format!("http://{}", silent.local_addr().unwrap()),
        )
        .with_environment([("GH_TOKEN", "ghp_pullrequests0123456789")])
        .with_gh_program(super::fixture::missing_gh())
        .with_timings(shaman::forge::ForgeTimings {
            request_timeout: PROGRESS_DEADLINE,
            ..super::fixture::quick()
        })
}

/// Pull request 7 as a Client links it to a Session begun on it.
fn unread_link() -> Value {
    json!({
        "pull_request": {
            "forge": "github", "host": "github.com",
            "repository": "acme/widget", "number": 7
        },
        "source": "checkout",
        "linked_at": 1,
        "snapshot": {
            "state": "open", "title": "As linked", "head_branch": "fix",
            "base_branch": "main", "checks_state": "pending",
            "review_decision": "none", "mergeability": "mergeable",
            "updated_at": 1, "synced_at": 1
        }
    })
}

/// A Server reaching the fake GitHub, running Git with the repositories'
/// configuration, on `clock`.
struct Served {
    server: RunningServer,
    _state: tempfile::TempDir,
    _config: tempfile::TempDir,
}

impl Served {
    async fn start(
        fake: &FakeGithub,
        repositories: &Repositories,
        clock: ServerClock,
    ) -> (Self, ControlledProvider) {
        let access = access_to(fake, &[("GH_TOKEN", "ghp_pullrequests0123456789")]);
        Self::reaching(access, repositories, clock).await
    }

    async fn reaching(
        access: ForgeAccess,
        repositories: &Repositories,
        clock: ServerClock,
    ) -> (Self, ControlledProvider) {
        Self::timed(access, repositories, clock, |timings| timings).await
    }

    /// One sweeping for Worktrees to Reclaim all the while, a day of whose
    /// threshold lasts `day`.
    async fn sweeping(
        fake: &FakeGithub,
        repositories: &Repositories,
        day: Duration,
    ) -> (Self, ControlledProvider) {
        let access = access_to(fake, &[("GH_TOKEN", "ghp_pullrequests0123456789")]);
        let clock = ServerClock::default();
        Self::timed(access, repositories, clock, |timings| {
            timings
                .with_worktree_reclaim_startup_delay(Duration::from_millis(10))
                .with_worktree_reclaim_interval(Duration::from_millis(10))
                .with_worktree_reclaim_day(day)
        })
        .await
    }

    async fn timed(
        access: ForgeAccess,
        repositories: &Repositories,
        clock: ServerClock,
        timed: impl FnOnce(ServerTimings) -> ServerTimings,
    ) -> (Self, ControlledProvider) {
        let state = tempfile::tempdir().unwrap();
        let config_root = tempfile::tempdir().unwrap();
        let config = ServerConfig::new(state.path(), "pull-requests".to_owned())
            .unwrap()
            .with_config_dir(config_root.path());
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            issue_read_budget: ISSUE_BUDGET,
            pull_request_read_budget: PULL_REQUEST_BUDGET,
            clock,
            ..ServerTimings::default()
        }
        .with_forge(access);
        let timings = timed(timings);
        let (runtime, provider) = ControlledProvider::new();
        let source_control =
            Arc::new(GitSourceControl::default().with_configuration_file(&repositories.config));
        let server = spawn_with_source_control(config, vec![runtime], timings, source_control)
            .await
            .expect("spawn the Server");
        (
            Self {
                server,
                _state: state,
                _config: config_root,
            },
            provider,
        )
    }

    async fn ask(&self, method: Method, path: &str, body: Value) -> reqwest::Response {
        let descriptor = self.server.descriptor();
        loopback_client()
            .request(method, format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&body)
            .send()
            .await
            .expect("ask the Server")
    }

    async fn answer<T: serde::de::DeserializeOwned>(&self, path: &str, body: Value) -> T {
        let response = self.ask(Method::POST, path, body).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap()
    }
}

#[tokio::test]
async fn a_number_alone_is_looked_for_upstream_first_then_in_origin() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let asked_of = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&asked_of);
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, number, _) = asked(field, variables);
        heard.lock().unwrap().push(repository.clone());
        match (repository.as_str(), number) {
            ("acme/widget", Some(7)) => {
                json!({"pullRequest": pull_request("acme/widget", 7, "OPEN", "abc", "acme")})
            }
            ("me/widget", Some(5)) => {
                json!({"pullRequest": pull_request("me/widget", 5, "OPEN", "def", "me")})
            }
            _ => json!({"pullRequest": null}),
        }
    });
    let (served, _provider) = Served::start(&fake, &repositories, ServerClock::default()).await;
    let directory = repositories.main.to_string_lossy().into_owned();

    let upstream: ResolvedPullRequest = served
        .answer(
            "/v1/git/resolve-pr",
            json!({"directory": directory, "reference": "gh pr checkout 7"}),
        )
        .await;
    assert_eq!(upstream.pull_request.repository, "acme/widget");
    assert_eq!(upstream.base_remote.as_deref(), Some("upstream"));
    assert_eq!(*asked_of.lock().unwrap(), ["acme/widget"]);

    let origin: ResolvedPullRequest = served
        .answer(
            "/v1/git/resolve-pr",
            json!({"directory": directory, "reference": "#5"}),
        )
        .await;
    assert_eq!(origin.pull_request.repository, "me/widget");
    assert_eq!(origin.base_remote.as_deref(), Some("origin"));
    assert_eq!(
        asked_of.lock().unwrap()[1..],
        ["acme/widget".to_owned(), "me/widget".to_owned()]
    );

    let named: ResolvedPullRequest = served
        .answer(
            "/v1/git/resolve-pr",
            json!({"directory": directory, "reference": "https://github.com/acme/widget/pull/7"}),
        )
        .await;
    assert_eq!(named.pull_request.number, 7);

    let unread = served
        .ask(
            Method::POST,
            "/v1/git/resolve-pr",
            json!({"directory": directory, "reference": "seven"}),
        )
        .await;
    assert_eq!(unread.status(), StatusCode::BAD_REQUEST);
    let missing = served
        .ask(
            Method::POST,
            "/v1/git/resolve-pr",
            json!({"directory": directory, "reference": "99"}),
        )
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_branch_s_pull_request_is_kept_as_long_as_its_state_says_and_announced_as_it_changes() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let main = &repositories.main;
    repositories.git(main, &["switch", "--quiet", "-c", "fix"]);
    let state = Arc::new(Mutex::new(Some("OPEN")));
    let answering = Arc::clone(&state);
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, _, branch) = asked(field, variables);
        assert_eq!(branch.as_deref(), Some("fix"));
        let nodes = match (*answering.lock().unwrap(), repository.as_str()) {
            (Some(state), "acme/widget") => vec![
                // Another's fork with a branch of the same name is not this
                // branch's.
                pull_request("acme/widget", 3, "OPEN", "zzz", "stranger"),
                pull_request("acme/widget", 7, state, "abc", "me"),
            ],
            _ => Vec::new(),
        };
        json!({"pullRequests": {"nodes": nodes}})
    });
    let (clock, hand) = ServerClock::manual();
    let (served, _provider) = Served::start(&fake, &repositories, clock).await;
    let mut catalog = open_catalog_stream(served.server.descriptor()).await;
    let directory = main.to_string_lossy().into_owned();
    let ask = |refresh: bool| json!({"directory": directory, "refresh": refresh});
    let reads = || fake.graphql_requests().len();

    let open: BranchPullRequestStatus = served.answer("/v1/git/branch-pr-status", ask(false)).await;
    let found = open
        .pull_request
        .as_ref()
        .expect("the branch has a pull request");
    assert_eq!(found.pull_request.number, 7);
    assert_eq!(found.snapshot.state, PullRequestState::Open);
    assert_eq!(reads(), 1);
    let announced = next_catalog_change_matching(&mut catalog, |change| {
        matches!(
            change,
            SessionCatalogChange::BranchPullRequestChanged { .. }
        )
    })
    .await;
    let SessionCatalogChange::BranchPullRequestChanged { status } = announced else {
        unreachable!()
    };
    assert_eq!(status.branch, "fix");

    // An open pull request is believed for a minute.
    let _: BranchPullRequestStatus = served.answer("/v1/git/branch-pr-status", ask(true)).await;
    hand.advance(Duration::from_secs(59));
    let _: BranchPullRequestStatus = served.answer("/v1/git/branch-pr-status", ask(true)).await;
    assert_eq!(reads(), 1);
    hand.advance(Duration::from_secs(1));
    *state.lock().unwrap() = None;
    let absent: BranchPullRequestStatus =
        served.answer("/v1/git/branch-pr-status", ask(true)).await;
    assert!(absent.pull_request.is_none());
    // Looked for in `upstream`'s repository, then `origin`'s.
    assert_eq!(reads(), 3);
    next_catalog_change_matching(&mut catalog, |change| {
        matches!(change, SessionCatalogChange::BranchPullRequestChanged { status } if status.pull_request.is_none())
    })
    .await;

    // None at all is believed for five.
    *state.lock().unwrap() = Some("MERGED");
    hand.advance(Duration::from_secs(4 * 60 + 59));
    let still: BranchPullRequestStatus = served.answer("/v1/git/branch-pr-status", ask(true)).await;
    assert!(still.pull_request.is_none());
    assert_eq!(reads(), 3);
    hand.advance(Duration::from_secs(1));
    let merged: BranchPullRequestStatus =
        served.answer("/v1/git/branch-pr-status", ask(true)).await;
    assert_eq!(
        merged.pull_request.unwrap().snapshot.state,
        PullRequestState::Merged
    );
    assert_eq!(reads(), 4);
    served.server.shutdown().await.unwrap();
}

/// Whoever asks of a branch while it is being read waits for that and is told
/// what it found, though the host has been asked already and is slow to say.
#[tokio::test]
async fn a_branch_asked_of_while_it_is_read_is_not_read_as_well() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let main = &repositories.main;
    repositories.git(main, &["switch", "--quiet", "-c", "fix"]);
    let reads = Arc::new(AtomicUsize::new(0));
    let read = Arc::clone(&reads);
    fake.on_graphql_request(move |request| {
        read.fetch_add(1, Ordering::SeqCst);
        let nodes = [pull_request("acme/widget", 7, "OPEN", "abc", "me")];
        let data = request
            .fields
            .iter()
            .map(|field| {
                let answer = json!({"pullRequests": {"nodes": nodes}});
                (field.key().to_owned(), answer)
            })
            .collect::<serde_json::Map<_, _>>();
        Some(FakeResponse::graphql_data(Value::Object(data)).after(Duration::from_secs(1)))
    });
    // Its clock stands still, so nothing falls due but as it is moved.
    let (clock, hand) = ServerClock::manual();
    let (served, _provider) = Served::start(&fake, &repositories, clock).await;
    let ask = async || {
        let status: BranchPullRequestStatus = served
            .answer(
                "/v1/git/branch-pr-status",
                json!({"directory": main, "refresh": true}),
            )
            .await;
        assert_eq!(status.pull_request.unwrap().pull_request.number, 7);
    };
    // Never read, and then read and due again.
    for times in 1..=2 {
        let meanwhile = async {
            timeout(PROGRESS_DEADLINE, async {
                while reads.load(Ordering::SeqCst) < times {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the host is asked");
            ask().await;
        };
        tokio::join!(ask(), meanwhile);
        assert_eq!(reads.load(Ordering::SeqCst), times);
        hand.advance(Duration::from_secs(60));
    }
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_branch_merged_from_the_commit_it_stands_at_has_shipped() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let main = &repositories.main;
    repositories.git(main, &["fetch", "--quiet", "upstream"]);
    repositories.git(main, &["switch", "--quiet", "-c", "fix", "upstream/fix"]);
    let head = repositories.head.clone();
    let merged_at = Arc::new(Mutex::new(head.clone()));
    let answering = Arc::clone(&merged_at);
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, _, _) = asked(field, variables);
        let nodes = if repository == "acme/widget" {
            vec![pull_request(
                "acme/widget",
                7,
                "MERGED",
                &answering.lock().unwrap(),
                "acme",
            )]
        } else {
            Vec::new()
        };
        json!({"pullRequests": {"nodes": nodes}})
    });
    let (served, _provider) = Served::start(&fake, &repositories, ServerClock::default()).await;
    let directory = main.to_string_lossy().into_owned();
    let _: BranchPullRequestStatus = served
        .answer(
            "/v1/git/branch-pr-status",
            json!({"directory": directory, "refresh": true}),
        )
        .await;
    let status: WorkingTreeStatus = served
        .answer(
            "/v1/git/working-tree-status",
            json!({"directory": directory}),
        )
        .await;
    assert_eq!(status.branch.as_deref(), Some("fix"));
    assert_eq!(status.default_base_branch.as_deref(), Some("upstream/main"));
    assert!(status.shipped_by_merged_pr);
    assert_eq!(status.ahead_of_default_count, 0);
    assert!(status.has_upstream);
    // Where each push goes is said, a new branch's where nothing says
    // otherwise.
    let to = |target: &Option<shaman::protocol::PushTarget>| {
        let target = target.as_ref().expect("it goes somewhere");
        (
            target.remote.clone(),
            target.branch.clone(),
            target.repository.clone(),
        )
    };
    let named = |text: &str| Some(text.to_owned());
    assert_eq!(
        to(&status.push_target),
        ("upstream".to_owned(), named("fix"), named("acme/widget"))
    );
    assert_eq!(
        to(&status.new_branch_push_target),
        ("origin".to_owned(), None, named("me/widget"))
    );

    // A commit past what was merged has not shipped.
    std::fs::write(main.join("more.txt"), "more\n").unwrap();
    repositories.git(main, &["add", "more.txt"]);
    repositories.git(main, &["commit", "--quiet", "-m", "more"]);
    let status: WorkingTreeStatus = served
        .answer(
            "/v1/git/working-tree-status",
            json!({"directory": directory}),
        )
        .await;
    assert!(!status.shipped_by_merged_pr);
    assert_eq!(status.ahead_of_default_count, 2);
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn many_pull_requests_statuses_are_read_in_one_batch() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, number, _) = asked(field, variables);
        match number {
            Some(404) => json!({"pullRequest": null}),
            Some(number) => {
                json!({"pullRequest": pull_request(&repository, number, "OPEN", "abc", "acme")})
            }
            None => Value::Null,
        }
    });
    let (served, _provider) = Served::start(&fake, &repositories, ServerClock::default()).await;
    let named = |number: u64| json!({"forge": "github", "host": "github.com", "repository": "acme/widget", "number": number});
    let statuses: PullRequestStatuses = served
        .answer(
            "/v1/pull-requests/statuses",
            json!({"pull_requests": [named(1), named(2), named(404)]}),
        )
        .await;
    assert_eq!(fake.graphql_batch_sizes(), [3]);
    let numbers = statuses
        .statuses
        .iter()
        .map(|status| status.pull_request.number)
        .collect::<Vec<_>>();
    assert_eq!(numbers, [1, 2, 404]);
    assert!(statuses.statuses[0].snapshot.is_some());
    assert!(statuses.statuses[2].snapshot.is_none());
    assert!(statuses.statuses[2].problem.is_some());
    served.server.shutdown().await.unwrap();
}

/// Waits until nothing stands at `path` any longer.
async fn gone(path: &Path) {
    timeout(PROGRESS_DEADLINE, async {
        while path.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} is Reclaimed", path.display()));
}

/// Waits until a sweep begun after this was asked has been over every Worktree
/// of `repositories`' clone. Each of two Worktrees nothing names is Reclaimed
/// in turn: the sweep that finds the second listed them after the one that took
/// the first was done.
async fn swept(repositories: &Repositories) {
    for _ in 0..2 {
        // Of a name of its own, since its branch may outlast it.
        let name = &format!("unwanted-{}", uuid::Uuid::new_v4().simple());
        let unwanted = repositories.main.join(".worktrees").join(name);
        repositories.git(
            &repositories.main,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                name,
                &spelled(&unwanted),
                "main",
            ],
        );
        crate::support::mark_managed(&unwanted);
        gone(&unwanted).await;
    }
}

#[tokio::test]
async fn a_worktree_checked_out_for_a_pull_request_is_kept_for_the_session_to_begin_there() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let head = repositories.head.clone();
    fake.on_graphql_field(
        "repository",
        move |_, _| json!({"pullRequest": pull_request("acme/widget", 7, "OPEN", &head, "acme")}),
    );
    let a_day = Duration::from_secs(24 * 60 * 60);
    let (served, mut provider) = Served::sweeping(&fake, &repositories, a_day).await;
    let checkout: PullRequestCheckout = served
        .answer(
            "/v1/git/checkout-pr",
            json!({"directory": repositories.main, "reference": "acme/widget#7", "mode": "worktree"}),
        )
        .await;
    let root = checkout.execution_directory.path;

    // Its Session's Prompt is still being written as the sweeps go by.
    swept(&repositories).await;
    assert!(root.join("fix.txt").exists(), "it is there to begin in");
    let snapshot: SessionSnapshot = served
        .answer(
            "/v1/sessions",
            serde_json::to_value(beginning(&root, &checkout.suggested_prompt)).unwrap(),
        )
        .await;
    let (session, turn) = at_work(&mut provider).await;
    turn.succeed();
    session.emit(shaman::provider::ProviderEvent::TurnCompleted);

    // The Session has come and gone: nothing is kept for it any longer.
    let path = format!("/v1/sessions/{}", snapshot.session.id);
    timeout(PROGRESS_DEADLINE, async {
        while !served
            .ask(Method::DELETE, &path, json!({}))
            .await
            .status()
            .is_success()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it is deleted once its Turn has settled");
    gone(&root).await;
    served.server.shutdown().await.unwrap();
}

/// A Session stands once its Agent has its first Turn. One refused before that
/// and deleted leaves the Worktree to whoever asks again, as does one whose
/// mark was cut short: that is kept as long as any, by when it was written.
#[tokio::test]
async fn a_worktree_is_kept_past_a_session_refused_there_and_a_mark_nobody_can_read() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let head = repositories.head.clone();
    fake.on_graphql_field(
        "repository",
        move |_, _| json!({"pullRequest": pull_request("acme/widget", 7, "OPEN", &head, "acme")}),
    );
    let a_day = Duration::from_secs(24 * 60 * 60);
    let (served, mut provider) = Served::sweeping(&fake, &repositories, a_day).await;
    let checkout: PullRequestCheckout = served
        .answer(
            "/v1/git/checkout-pr",
            json!({"directory": repositories.main, "reference": "acme/widget#7", "mode": "worktree"}),
        )
        .await;
    let root = checkout.execution_directory.path;
    let snapshot: SessionSnapshot = served
        .answer(
            "/v1/sessions",
            serde_json::to_value(beginning(&root, &checkout.suggested_prompt)).unwrap(),
        )
        .await;
    timeout(PROGRESS_DEADLINE, provider.next_start())
        .await
        .expect("its Provider is asked for")
        .fail("not signed in");
    let path = format!("/v1/sessions/{}", snapshot.session.id);
    timeout(PROGRESS_DEADLINE, async {
        while !served
            .ask(Method::DELETE, &path, json!({}))
            .await
            .status()
            .is_success()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it is deleted once its Turn has failed");
    swept(&repositories).await;
    assert!(root.join("fix.txt").exists(), "it is there to ask again in");

    let registration = repositories.git(&root, &["rev-parse", "--absolute-git-dir"]);
    let mark = Path::new(&registration).join("shaman-awaiting-session");
    for unreadable in ["", "soon", "99999999999999999"] {
        std::fs::write(&mark, unreadable).unwrap();
        swept(&repositories).await;
        assert!(root.join("fix.txt").exists(), "{unreadable:?}");
    }
    std::fs::File::options()
        .write(true)
        .open(&mark)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - 400 * a_day)
        .unwrap();
    gone(&root).await;
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_worktree_checked_out_for_a_session_that_never_begins_is_reclaimed_past_the_threshold() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let head = repositories.head.clone();
    fake.on_graphql_field(
        "repository",
        move |_, _| json!({"pullRequest": pull_request("acme/widget", 7, "OPEN", &head, "acme")}),
    );
    let (served, _provider) =
        Served::sweeping(&fake, &repositories, Duration::from_millis(1)).await;
    let checkout: PullRequestCheckout = served
        .answer(
            "/v1/git/checkout-pr",
            json!({"directory": repositories.main, "reference": "acme/widget#7", "mode": "worktree"}),
        )
        .await;
    gone(&checkout.execution_directory.path).await;
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_begun_on_a_checked_out_pull_request_is_told_of_it_once() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let head = repositories.head.clone();
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, number, _) = asked(field, variables);
        match (repository.as_str(), number) {
            ("acme/widget", Some(7)) => {
                json!({"pullRequest": pull_request("acme/widget", 7, "OPEN", &head, "acme")})
            }
            _ => json!({"pullRequest": null}),
        }
    });
    let (served, mut provider) = Served::start(&fake, &repositories, ServerClock::default()).await;
    let directory = repositories.main.to_string_lossy().into_owned();
    // How this one Repository has its remote reached, which the user's own Git
    // would do as well.
    let reached = repositories.main.join(".git").join("reached");
    let through = format!(
        "touch '{}'; git-upload-pack",
        reached.to_string_lossy().replace('\\', "/")
    );
    let key = "remote.upstream.uploadpack";
    repositories.git(&repositories.main, &["config", key, &through]);
    let checkout: PullRequestCheckout = served
        .answer(
            "/v1/git/checkout-pr",
            json!({"directory": directory, "reference": "7", "mode": "worktree"}),
        )
        .await;
    assert!(reached.exists());
    let root = checkout.execution_directory.path.clone();
    assert!(
        root.ends_with(Path::new(".worktrees").join("pr-7-fix")),
        "{root:?}"
    );
    assert!(checkout.is_on_pr_head);
    assert!(checkout.pushable);
    assert_eq!(checkout.branch, "fix");
    assert_eq!(checkout.suggested_prompt, "Work on PR #7: Fix it");
    assert_eq!(
        repositories.git(&root, &["rev-parse", "HEAD"]),
        repositories.head
    );

    let request = CreateSessionRequest {
        linked_pull_requests: vec![checkout.link.clone()],
        ..beginning(&root, &checkout.suggested_prompt)
    };
    let snapshot: SessionSnapshot = served
        .answer("/v1/sessions", serde_json::to_value(&request).unwrap())
        .await;
    assert_eq!(snapshot.linked_pull_requests.len(), 1);
    assert_eq!(snapshot.linked_pull_requests[0].pull_request.number, 7);
    let (session, turn) = at_work(&mut provider).await;
    assert_eq!(turn.prompt(), "Work on PR #7: Fix it");
    let told = turn
        .reports()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].contains("Pull request #7 of acme/widget"),
        "{}",
        told[0]
    );
    assert!(told[0].contains("\nFixes the widget.\n"), "{}", told[0]);

    // While it works there, its Worktree is switched to no other branch.
    let refused = served
        .ask(
            Method::POST,
            "/v1/git/checkout-pr",
            json!({"directory": root, "reference": "7", "mode": "local"}),
        )
        .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    let error: SessionError = refused.json().await.unwrap();
    assert_eq!(error.code, SessionErrorCode::WorkingSession);
    assert!(
        error
            .message
            .starts_with("a session is working in this worktree")
    );

    // Nor, its pull request having moved on, from under its Turn.
    repositories.commit(&repositories.seed, "later.txt");
    for published in ["fix", "refs/pull/7/head"] {
        repositories.git(
            &repositories.seed,
            &[
                "push",
                "--quiet",
                &spelled(&repositories.upstream),
                &format!("fix:{published}"),
            ],
        );
    }
    let reused: PullRequestCheckout = served
        .answer(
            "/v1/git/checkout-pr",
            json!({"directory": directory, "reference": "7", "mode": "worktree"}),
        )
        .await;
    assert!(reused.reused_worktree);
    assert!(!reused.is_on_pr_head);
    assert_eq!(reused.execution_directory.path, root);
    assert_eq!(
        repositories.git(&root, &["rev-parse", "HEAD"]),
        repositories.head
    );

    // The Turn commits and ends: the branch of a Worktree someone looked at
    // is read again then, though no client's catalog is open to observe it.
    let _: WorkingTreeStatus = served
        .answer("/v1/git/working-tree-status", json!({"directory": root}))
        .await;
    let branch_reads = || {
        fake.graphql_requests()
            .iter()
            .filter(|request| request.query.contains("headRefName:"))
            .count()
    };
    assert_eq!(branch_reads(), 0);
    repositories.commit(&root, "more.txt");
    turn.succeed();
    session.emit(shaman::provider::ProviderEvent::TurnCompleted);
    timeout(PROGRESS_DEADLINE, async {
        while branch_reads() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the branch is read again as the Turn ends");

    // The Session links it, and lists it as linked.
    let linked: shaman::protocol::PullRequestLinkedSessionsAnswer = served
        .answer(
            "/v1/pull-requests/linked-sessions",
            json!({"pull_requests": [checkout.link.pull_request]}),
        )
        .await;
    assert_eq!(linked.pull_requests[0].session_ids, [snapshot.session.id]);
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_fork_s_branch_keeps_the_pull_request_it_was_checked_out_for() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let head = repositories.head.clone();
    let title = Arc::new(Mutex::new("Fix it"));
    let answering = Arc::clone(&title);
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, number, _) = asked(field, variables);
        if let (Some(7), "acme/widget") = (number, repository.as_str()) {
            let mut fork = pull_request("acme/widget", 7, "OPEN", &head, "forker");
            fork["isCrossRepository"] = json!(true);
            fork["maintainerCanModify"] = json!(true);
            fork["title"] = json!(*answering.lock().unwrap());
            json!({"pullRequest": fork})
        } else {
            json!({"pullRequest": null, "pullRequests": {"nodes": []}})
        }
    });
    let (clock, hand) = ServerClock::manual();
    let (served, _provider) = Served::start(&fake, &repositories, clock).await;
    let checkout: PullRequestCheckout = served
        .answer(
            "/v1/git/checkout-pr",
            json!({"directory": repositories.main, "reference": "7", "mode": "worktree"}),
        )
        .await;
    assert!(checkout.pushable);
    assert_eq!(
        repositories.git(
            &repositories.main,
            &["config", "--local", "branch.fix.pushRemote"]
        ),
        "https://github.com/forker/widget.git"
    );
    // Neither its name nor `origin` says whose it is, and it is still found
    // once it falls due.
    *title.lock().unwrap() = "Fix it well";
    hand.advance(Duration::from_secs(60));
    let status: BranchPullRequestStatus = served
        .answer(
            "/v1/git/branch-pr-status",
            json!({"directory": checkout.execution_directory.path, "refresh": true}),
        )
        .await;
    let found = status
        .pull_request
        .expect("the branch keeps its pull request");
    assert_eq!(found.pull_request.number, 7);
    assert_eq!(found.snapshot.title, "Fix it well");
    served.server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_session_begins_on_what_its_link_says_where_the_host_is_silent() {
    // Accepts every connection, and answers none.
    let silent = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let repositories = Repositories::new();
    let access = access_unanswered(&silent);
    let (served, mut provider) =
        Served::reaching(access, &repositories, ServerClock::default()).await;
    let begun: SessionSnapshot = timeout(
        PROGRESS_DEADLINE / 2,
        served.answer(
            "/v1/sessions",
            json!({
                "agent_selection": null,
                "execution_directory": {"path": repositories.main},
                "prompt": {"id": PromptId::new(), "text": "Go", "skill_invocations": []},
                "linked_pull_requests": [unread_link()]
            }),
        ),
    )
    .await
    .expect("the Session begins without its host");
    assert_eq!(begun.linked_pull_requests.len(), 1);
    let (_session, turn) = at_work(&mut provider).await;
    let told = turn.reports()[0].to_string();
    assert!(told.contains("As linked"), "{told}");
    assert!(
        told.contains("could not be read when the Session began.)"),
        "{told}"
    );
    assert!(
        told.ends_with("with the read_ci_logs tool."),
        "and is sent to the Tools that read it later: {told}"
    );
    served.server.shutdown().await.unwrap();
}

/// What a Session is begun from is read all at once: the host, silent, has
/// been asked for its issue and for its pull request before either is given
/// up. Nor does one refused for its issues wait on a pull request.
#[tokio::test]
async fn a_session_begun_from_an_issue_and_a_pull_request_waits_on_both_at_once() {
    // Takes every connection, and answers none.
    let silent = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let repositories = Repositories::new();
    let access = access_unanswered(&silent).with_timings(shaman::forge::ForgeTimings {
        request_timeout: NEVER,
        ..super::fixture::quick()
    });
    // Each is waited on for longer than this waits for anything, so what is
    // waited on first keeps whatever is asked after it from being asked.
    let (served, mut provider) =
        Served::timed(access, &repositories, ServerClock::default(), |timings| {
            ServerTimings {
                issue_read_budget: NEVER,
                pull_request_read_budget: NEVER,
                ..timings
            }
        })
        .await;
    let begin = |text: &str, issues: Vec<u64>| {
        let issues = issues
            .into_iter()
            .map(|key| {
                json!({"issue": {
                    "tracker": "github", "host": "github.com", "site": "",
                    "scope": "acme/widget", "key": key.to_string()
                }})
            })
            .collect::<Vec<_>>();
        let mut begun = serde_json::to_value(beginning(&repositories.main, text)).unwrap();
        begun["linked_issues"] = json!(issues);
        begun["linked_pull_requests"] = json!([unread_link()]);
        begun
    };
    let mut many = begin("Again", (1..=100).collect());
    // Told from the pull request asked for below, should it be asked for too.
    many["linked_pull_requests"][0]["pull_request"]["number"] = json!(8);
    let refused = timeout(
        PROGRESS_DEADLINE,
        served.ask(Method::POST, "/v1/sessions", many),
    )
    .await
    .expect("one refused for its issues waits on no pull request");
    assert!(refused.status().is_client_error(), "{}", refused.status());

    let asked_for_both = async move {
        let mut asked = Vec::new();
        let (mut issue, mut pull_request) = (false, false);
        while !(issue && pull_request) {
            let (mut connection, _) = silent.accept().await.unwrap();
            let mut said = Vec::new();
            while !said.ends_with(b"}")
                && tokio::io::AsyncReadExt::read_buf(&mut connection, &mut said)
                    .await
                    .is_ok_and(|read| read != 0)
            {}
            let said = String::from_utf8_lossy(&said);
            issue |= said.contains("query IssueDetail");
            pull_request |= said.contains("pullRequest(number") && said.contains("_number\":7");
            asked.push(connection);
        }
        // Hung up on, each is given up at once, and no more is asked.
    };
    let asked_for_both = async {
        timeout(PROGRESS_DEADLINE, asked_for_both)
            .await
            .expect("each is asked for with the other unanswered");
    };
    let (session, ()) = tokio::join!(
        served.answer::<SessionSnapshot>("/v1/sessions", begin("Go", vec![3])),
        asked_for_both
    );
    assert_eq!(session.linked_issues.len(), 1);
    assert_eq!(session.linked_pull_requests.len(), 1);
    let (_session, turn) = at_work(&mut provider).await;
    assert_eq!(turn.reports().len(), 2, "told of each");
    served.server.shutdown().await.unwrap();
}

/// A Turn that pushes its branch and opens the pull request moves nothing a
/// Worktree stands on: the branch, read as having none a moment before, is
/// read again as the Turn ends rather than five minutes later.
#[tokio::test]
async fn a_pull_request_opened_by_a_turn_is_found_as_the_turn_ends() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let main = &repositories.main;
    repositories.git(main, &["switch", "--quiet", "-c", "topic"]);
    repositories.commit(main, "topic.txt");
    repositories.git(main, &["push", "--quiet", "-u", "origin", "topic"]);
    let opened = Arc::new(Mutex::new(false));
    let answering = Arc::clone(&opened);
    fake.on_graphql_field("repository", move |field, variables| {
        let (repository, _, _) = asked(field, variables);
        let nodes = if *answering.lock().unwrap() && repository == "acme/widget" {
            vec![pull_request("acme/widget", 12, "OPEN", "abc", "me")]
        } else {
            Vec::new()
        };
        json!({"pullRequests": {"nodes": nodes}})
    });
    // Its clock stands still, so nothing falls due.
    let (clock, _hand) = ServerClock::manual();
    let (served, mut provider) = Served::start(&fake, &repositories, clock).await;
    let begun = serde_json::to_value(beginning(main, "Open a pull request")).unwrap();
    let _: SessionSnapshot = served.answer("/v1/sessions", begun).await;
    let (session, turn) = at_work(&mut provider).await;
    let ask = || json!({"directory": main, "refresh": true});
    let absent: BranchPullRequestStatus = served.answer("/v1/git/branch-pr-status", ask()).await;
    assert!(absent.pull_request.is_none());

    *opened.lock().unwrap() = true;
    turn.succeed();
    session.emit(shaman::provider::ProviderEvent::TurnCompleted);
    let found = timeout(PROGRESS_DEADLINE, async {
        loop {
            let status: BranchPullRequestStatus =
                served.answer("/v1/git/branch-pr-status", ask()).await;
            if let Some(found) = status.pull_request {
                break found;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the pull request is found as the Turn ends");
    assert_eq!(found.pull_request.number, 12);
    served.server.shutdown().await.unwrap();
}

/// A remote that takes the fetch and says nothing holds up the checkout
/// alone: a Turn of the same Repository begins meanwhile.
#[tokio::test]
async fn a_fetch_under_way_keeps_no_turn_of_its_repository_waiting() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    let repositories = Repositories::new();
    let head = repositories.head.clone();
    fake.on_graphql_field(
        "repository",
        move |_, _| json!({"pullRequest": pull_request("acme/widget", 7, "OPEN", &head, "acme")}),
    );
    let silent = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    // Spelled without `.git`, which the fixture's own rewriting passes over.
    let unanswered = "https://github.com/acme/widget";
    for (key, value) in [
        ("remote.upstream.url".to_owned(), unanswered),
        (
            format!("url.git://{}/w.insteadOf", silent.local_addr().unwrap()),
            unanswered,
        ),
    ] {
        repositories.git(&repositories.main, &["config", &key, value]);
    }
    let (served, mut provider) = Served::start(&fake, &repositories, ServerClock::default()).await;
    let checkout = served.ask(
        Method::POST,
        "/v1/git/checkout-pr",
        json!({"directory": repositories.main, "reference": "7", "mode": "worktree"}),
    );
    let working = async {
        let (mut connection, _) = timeout(PROGRESS_DEADLINE, silent.accept())
            .await
            .expect("Git reaches for the remote")
            .unwrap();
        let mut asked = [0];
        tokio::io::AsyncReadExt::read_exact(&mut connection, &mut asked)
            .await
            .unwrap();
        let begun = serde_json::to_value(beginning(&repositories.main, "Go")).unwrap();
        // Well before Git itself gives the remote up.
        let _: SessionSnapshot = timeout(PROGRESS_DEADLINE, served.answer("/v1/sessions", begun))
            .await
            .expect("the Session begins while the fetch is under way");
        let at_work = at_work(&mut provider).await;
        // Let go, the fetch fails and nothing is checked out.
        drop(connection);
        at_work
    };
    let (refused, _at_work) = tokio::join!(checkout, working);
    assert_eq!(refused.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!repositories.main.join(".worktrees").exists());
    served.server.shutdown().await.unwrap();
}
