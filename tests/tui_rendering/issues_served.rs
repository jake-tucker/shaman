//! The Issues browser end to end: the TUI's own run loop over a Server in
//! process whose GitHub is the suites' fake, driven by the keys a reader
//! presses and read by the frames it draws.

use std::{process::Command, time::Duration};

use crossterm::event::{Event as InputEvent, KeyCode, KeyEvent, KeyModifiers};
use reqwest::Method;
use serde_json::{Value, json};
use shaman::{
    forge::{ForgeAccess, ForgeTimings},
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{AgentId, AgentIdentity, AgentSelection, LandingChoice, ModelId, ProviderId},
    server::ServerTimings,
    tui::{Application, HeadlessRun, TerminalFacts},
};

use crate::{
    support::{
        fake_github::{FakeGithub, FakeResponse, Flavor, GraphqlRequest},
        paired_servers::HostedServer,
    },
    tui_rendering::{
        deadlines::PROGRESS_DEADLINE,
        support::{buffer_rows, rendered_application_buffer},
    },
};

const REPOSITORY: &str = "acme/widgets";

fn is(request: &GraphqlRequest, operation: &str) -> bool {
    request.query.contains(&format!("query {operation}("))
}

fn node(number: u64) -> Value {
    json!({
        "__typename": "Issue",
        "id": format!("I_{number}"),
        "number": number,
        "title": format!("Menu {number} wobbles"),
        "body": "It **wobbles**.\n\n![Shot](https://github.com/user-attachments/assets/shot.png)",
        "state": "OPEN",
        "stateReason": null,
        "url": format!("https://github.com/{REPOSITORY}/issues/{number}"),
        "createdAt": "2026-01-01T00:00:00Z",
        "updatedAt": format!("2026-01-01T00:00:{number:02}Z"),
        "viewerCanUpdate": true,
        "viewerCanReact": true,
        "author": { "login": "octocat", "id": "U_1" },
        "repository": { "nameWithOwner": REPOSITORY },
        "labels": { "pageInfo": { "hasNextPage": false }, "nodes": [{ "name": "bug" }] },
        "assignees": { "pageInfo": { "hasNextPage": false }, "nodes": [] },
        "comments": {
            "totalCount": 0,
            "pageInfo": { "hasPreviousPage": false },
            "nodes": [],
        },
    })
}

/// Has `github` hold issues 7 and 8 of [`REPOSITORY`], and take a comment on
/// either.
fn hold_issues(github: &FakeGithub) {
    github
        .on_graphql_request(|request| {
            if is(request, "IssueSearch") {
                return Some(FakeResponse::graphql_data(json!({
                    "viewer": { "login": "octocat" },
                    "search": {
                        "pageInfo": { "hasNextPage": false },
                        "nodes": [node(8), node(7)],
                    },
                })));
            }
            let number = request.variables["number"].as_u64()?;
            if is(request, "IssueDetail") {
                return Some(FakeResponse::graphql_data(json!({
                    "repository": { "viewerPermission": "WRITE", "issue": node(number) },
                })));
            }
            is(request, "IssueNodeKind").then(|| {
                FakeResponse::graphql_data(json!({ "repository": { "issueOrPullRequest": {
                    "__typename": "Issue",
                    "id": format!("I_{number}"),
                    "repository": { "nameWithOwner": REPOSITORY },
                } } }))
            })
        })
        .on_graphql_field("repository", |_, _| json!({ "hasIssuesEnabled": true }))
        .on(
            Method::POST,
            "/repos/acme/widgets/issues/7/comments",
            FakeResponse::status(201).with_json(json!({
                "node_id": "IC_1",
                "body": "On it",
                "user": { "login": "octocat", "node_id": "U_1" },
                "created_at": "2026-01-02T00:00:00Z",
            })),
        );
}

fn git(directory: &std::path::Path, arguments: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments)
        .current_dir(directory)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

pub fn identity() -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new("claude"),
        selection: opus(),
    }
}

pub fn opus() -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new("claude"),
        model: ModelId::new("opus"),
        options: Vec::new(),
    }
}

/// A reader at the terminal: the keys they press, and the frames they see.
pub struct Reader(pub HeadlessRun);

/// How long anything here is waited for. Each runs a Server, its Git and its
/// Forge beside the terminal, dozens of processes one after another: a machine
/// slow at that is slow, and nothing is wrong, so this is only where a test
/// gives up.
const GIVES_UP_AFTER: Duration = Duration::from_secs(180);

impl Reader {
    pub fn press(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.0
            .deliver(InputEvent::Key(KeyEvent::new(code, modifiers)))
            .expect("deliver a key press");
    }

    pub fn write(&mut self, text: &str) {
        for character in text.chars() {
            self.press(KeyCode::Char(character), KeyModifiers::NONE);
        }
    }

    /// Waits on `answer`, the run going on meanwhile.
    pub async fn waiting_on<T>(&mut self, answer: impl Future<Output = T>) -> T {
        tokio::time::timeout(GIVES_UP_AFTER, async {
            tokio::select! {
                answer = answer => answer,
                ended = self.0.until(|_| None::<()>) => panic!("the run ended: {ended:?}"),
            }
        })
        .await
        .unwrap_or_else(|_| {
            let frame = rendered_application_buffer(self.0.application(), 140, 40);
            panic!(
                "the answer never comes; last:\n{}",
                buffer_rows(&frame).join("\n")
            )
        })
    }

    /// Waits until a frame draws each of `expected`, answering it.
    pub async fn sees(&mut self, expected: &[&str]) -> String {
        self.sees_without(expected, &[]).await
    }

    /// Waits until a frame draws each of `expected` and none of `gone`,
    /// answering it.
    pub async fn sees_without(&mut self, expected: &[&str], gone: &[&str]) -> String {
        let last = std::cell::RefCell::new(String::new());
        let seen = tokio::time::timeout(
            GIVES_UP_AFTER,
            self.0.until(|application| {
                let frame =
                    buffer_rows(&rendered_application_buffer(application, 140, 40)).join("\n");
                let drawn = expected.iter().all(|text| frame.contains(text))
                    && !gone.iter().any(|text| frame.contains(text));
                last.replace(frame.clone());
                drawn.then_some(frame)
            }),
        )
        .await;
        match seen {
            Ok(frame) => frame.expect("the run goes on"),
            Err(_) => panic!(
                "{expected:?} is never drawn without {gone:?}; last:\n{}",
                last.borrow()
            ),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_issue_is_listed_read_commented_on_and_a_session_begun_from_it() {
    let github = FakeGithub::start(Flavor::DotCom).await;
    hold_issues(&github);
    let mut server = HostedServer::start(
        "tui-issues",
        ServerTimings {
            sse_keepalive_interval: Duration::from_millis(50),
            ..ServerTimings::default()
        }
        // No Errand is answered here: a title and a worktree's name are done
        // without.
        .with_errand_timeout(Duration::from_millis(50))
        .with_worktree_naming_timeout(Duration::from_millis(50))
        .with_forge(
            ForgeAccess::default()
                .for_loopback_fixtures()
                .with_origin("api.github.com", github.origin())
                .with_environment([("GH_TOKEN", "ghp_token")])
                .with_gh_program(std::env::temp_dir().join("shaman-tui-issues-no-gh"))
                .with_timings(ForgeTimings {
                    secret_store_timeout: Duration::from_millis(200),
                    ..ForgeTimings::default()
                }),
        ),
    )
    .await;
    let widgets = server.workspace().join("widgets");
    std::fs::create_dir_all(&widgets).expect("make the Repository's directory");
    git(&widgets, &["init", "--quiet", "--initial-branch", "main"]);
    git(
        &widgets,
        &["remote", "add", "origin", "https://github.com/acme/widgets"],
    );
    git(
        &widgets,
        &["commit", "--quiet", "--allow-empty", "--message", "Begin"],
    );

    let connect = || {
        ManagedClient::connect(
            ManagedClientConfig::new(server.state_base(), "tui-issues")
                .expect("configure the Client")
                .with_startup_timeout(PROGRESS_DEADLINE),
        )
    };
    // The agent new Sessions begin on was chosen here before.
    connect()
        .await
        .expect("attach a Client")
        .remember_landing_choice(&LandingChoice::AgentSelection(opus()))
        .await
        .expect("choose the agent");
    let client = connect().await.expect("attach the Client");
    // The Server has seen no Session: the directory the TUI opens in is
    // enough for its Repository's issues to be listed.
    let application = Application::new(&widgets, TerminalFacts::default());
    let mut reader = Reader(HeadlessRun::new(application, client));
    // A Server nobody has used yet offers Onboarding, which Esc leaves.
    reader.sees(&["Onboarding"]).await;
    reader.press(KeyCode::Esc, KeyModifiers::NONE);
    reader.sees(&["Connected", "main"]).await;

    reader.write("/issues");
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    reader
        .sees(&["← Sessions", "#8 widgets", "#7 widgets", "Menu 7 wobbles"])
        .await;
    reader.press(KeyCode::Char('j'), KeyModifiers::NONE);
    reader
        .sees(&[
            "● Open · acme/widgets #7 · by octocat",
            "It wobbles.",
            "[image: Shot ↗]",
            "[c] Add comment",
            "Linked sessions (0)",
        ])
        .await;

    reader.press(KeyCode::Char('c'), KeyModifiers::NONE);
    reader.write("On it");
    reader.press(KeyCode::Char('s'), KeyModifiers::CONTROL);
    reader
        .sees(&["▎ octocat", "▎ On it", "1 comment", "Added the comment"])
        .await;
    assert_eq!(
        github.rest_calls_to(Method::POST, "/repos/acme/widgets/issues/7/comments"),
        1
    );

    // The Landing is ready to begin from it, standing in the current worktree.
    reader.press(KeyCode::Char('S'), KeyModifiers::NONE);
    reader.sees(&["#7 Menu 7 wobbles [×]", "main"]).await;
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    let started = reader.waiting_on(server.provider.next_start()).await;
    assert_eq!(
        shaman::paths::canonical(started.execution_directory()).expect("canonical execution dir"),
        shaman::paths::canonical(&widgets).expect("canonical widgets dir"),
        "by default it works in the current worktree rather than creating a new worktree"
    );
    let mut session = started.succeed(identity());
    let turn = reader.waiting_on(session.next_turn()).await;
    assert_eq!(turn.prompt(), "Work on #7: Menu 7 wobbles");
    let told = format!("{:?}", turn.reports());
    assert!(
        told.contains("It **wobbles**"),
        "the Agent is told what the issue says: {told}"
    );
    turn.succeed();
    let frame = reader.sees(&["Work on #7: Menu 7 wobbles"]).await;
    assert!(
        !frame.contains("It wobbles."),
        "what the issue says is the Agent's, and no message shows it:\n{frame}"
    );

    // Come back to, the issue names the Session begun from it.
    reader.press(KeyCode::Char('x'), KeyModifiers::CONTROL);
    reader.press(KeyCode::Char('i'), KeyModifiers::NONE);
    reader.sees(&["Linked sessions (1)", "started here"]).await;
}
