//! The Issues browser against a real Server in this process whose GitHub is the suites' fake: an issue is listed, read
//! with its private image fetched through the Server and drawn, commented on, and a Session begun from it in a Worktree
//! of its own, by what a reader presses and what the window draws.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use rune::{Key, KeyEvent, Mods};
use serde_json::{Value, json};
use shaman::forge::{ForgeAccess, ForgeTimings};
use shaman_client_model::issues::InspectorItem;

use super::{Scripted, Served, TestServer, runtime};
use crate::issues::{ISSUES_BUTTON_KEY, inbox, inspector, reader};
use crate::testing::{find, press, rect, said_by, within};

#[allow(
    dead_code,
    reason = "the suites' fake GitHub, of which the tests here ask only part"
)]
#[path = "../../../../tests/support/fake_github.rs"]
pub(super) mod fake_github;

use fake_github::{FakeGithub, FakeResponse, Flavor, GraphqlRequest};

const REPOSITORY: &str = "acme/widgets";
const SHOT: &str = "https://github.com/user-attachments/assets/shot.png";

fn is(request: &GraphqlRequest, operation: &str) -> bool {
    request.query.contains(&format!("query {operation}("))
}

fn node(number: u64) -> Value {
    json!({
        "__typename": "Issue",
        "id": format!("I_{number}"),
        "number": number,
        "title": format!("Menu {number} wobbles"),
        "body": format!("It **wobbles**.\n\n<img width=\"40\" alt=\"The wobble\" src=\"{SHOT}\">"),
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
        "closedByPullRequestsReferences": {
            "pageInfo": { "hasNextPage": false },
            "nodes": [{
                "__typename": "PullRequest",
                "number": 40,
                "title": "Steady the menu",
                "url": format!("https://github.com/{REPOSITORY}/pull/40"),
                "state": "OPEN",
                "repository": { "nameWithOwner": REPOSITORY },
            }],
        },
        "comments": {
            "totalCount": 0,
            "pageInfo": { "hasPreviousPage": false },
            "nodes": [],
        },
    })
}

/// Has `github` hold issues 7 and 8 of [`REPOSITORY`], the image each shows, and take a comment on the first.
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
        .on_graphql_field("repository", |_, _| {
            json!({ "hasIssuesEnabled": true, "pullRequest": {
                "number": 40,
                "url": format!("https://github.com/{REPOSITORY}/pull/40"),
                "title": "Steady the menu",
                "body": "",
                "state": "OPEN",
                "isDraft": false,
                "headRefName": "steady",
                "baseRefName": "main",
                "headRefOid": "0123456789abcdef0123456789abcdef01234567",
                "updatedAt": "2026-01-01T00:00:00Z",
                "mergeable": "MERGEABLE",
                "reviewDecision": null,
                "author": { "login": "octocat" },
                "commits": { "nodes": [{ "commit": {
                    "statusCheckRollup": { "state": "FAILURE" },
                } }] },
            } })
        })
        .on_path(
            Method::GET,
            "/user-attachments/assets/shot.png",
            FakeResponse::png(),
        )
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

pub(super) fn git(directory: &Path, arguments: &[&str]) {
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

pub(super) fn write(served: &mut Served, words: &str) {
    for character in words.chars() {
        served.rt.key(KeyEvent {
            key: Key::Text(character.to_string()),
            mods: Mods::default(),
        });
        served.rt.frame(0.0);
    }
}

/// Presses what is keyed `key` once it is drawn and has come to rest in view.
pub(super) fn push(served: &mut Served, key: &str) {
    served.until(&format!("{key} is drawn"), |rt| find(rt, key).map(|_| ()));
    let shown = key.to_owned();
    served.rt.update(move |_, tx| tx.scroll_into_view(shown));
    for _ in 0..3 {
        served.rt.frame(0.5);
    }
    press(&mut served.rt, key);
}

#[test]
fn an_issue_is_listed_read_with_its_image_commented_on_and_a_session_begun_from_it() {
    let tokio = runtime();
    let github = tokio.block_on(FakeGithub::start(Flavor::DotCom));
    hold_issues(&github);
    let forge = ForgeAccess::default()
        .for_loopback_fixtures()
        .with_origin("api.github.com", github.origin())
        .with_origin("github.com", github.origin())
        .with_environment([("GH_TOKEN", "ghp_token")])
        .with_gh_program(std::env::temp_dir().join("shaman-desktop-issues-no-gh"))
        .with_timings(ForgeTimings {
            secret_store_timeout: Duration::from_millis(200),
            ..ForgeTimings::default()
        });
    let server = tokio.block_on(TestServer::start_with_provider(
        (
            tempfile::tempdir().expect("the Server's state directory"),
            tempfile::tempdir().expect("the Server's config root"),
            tempfile::tempdir().expect("the Server's data directory"),
        ),
        "desktop-issues",
        Arc::new(Scripted {
            // Preparing a Worktree reads what Skills stand in it.
            offers_skills: true,
            ..Scripted::claude()
        }),
        true,
        move |_, timings| {
            // No Errand is answered here: a title and a worktree's name are done without.
            *timings = std::mem::take(timings)
                .with_errand_timeout(Duration::from_millis(50))
                .with_worktree_naming_timeout(Duration::from_millis(50))
                .with_forge(forge);
        },
        None,
    ));
    let holder = tempfile::tempdir().expect("a directory for the Repository");
    let widgets = holder.path().join("widgets");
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
    // A Session worked there before is what has the Server know the Repository.
    tokio.block_on(server.begin(&widgets, "Look around"));

    let mut served = Served::on(&server);
    push(&mut served, ISSUES_BUTTON_KEY);
    let row = served.until("the issues are listed", |rt| {
        let rows = rt.state.model.issues().rows();
        (rows.len() == 2)
            .then(|| rows.into_iter().find(|row| row.summary.issue.key == "7"))
            .flatten()
            .map(|row| inbox::row_key(&row.at))
    });
    push(&mut served, &row);
    served.until("the issue is read whole", |rt| {
        (said_by(rt, reader::TITLE_KEY).as_deref() == Some("Menu 7 wobbles")
            && said_by(rt, reader::BODY_KEY).is_some_and(|said| said.contains("wobbles")))
        .then_some(())
    });

    // Its image comes through the Server, whose credentials alone reach it.
    let image = format!("{}-image-0", reader::BODY_KEY);
    served.until("its image is drawn", |rt| {
        find(rt, &image).filter(|drawn| {
            drawn.label.as_deref() == Some("The wobble") && rect(rt, &image).w == 1.0
        })
    });
    let fetched = github.requests_to_path("/user-attachments/assets/shot.png");
    assert!(!fetched.is_empty(), "GitHub was asked for it");

    // How the checks of the pull request closing it stand, read of the Server once for the issue's reading.
    let named = inspector::item_key(&InspectorItem::PullRequest(format!(
        "https://github.com/{REPOSITORY}/pull/40"
    )));
    served.until("its pull request's checks are said", |rt| {
        within(rt, &named)
            .iter()
            .any(|drawn| drawn.text.as_deref() == Some("Checks failing"))
            .then_some(())
    });
    push(&mut served, reader::COMMENT_KEY);
    write(&mut served, "On it");
    push(&mut served, reader::SEND_KEY);
    served.until("the comment stands in the thread", |rt| {
        within(rt, reader::READER_KEY)
            .iter()
            .any(|drawn| drawn.text.as_deref() == Some("Added the comment"))
            .then_some(())
    });
    assert_eq!(
        github.rest_calls_to(Method::POST, "/repos/acme/widgets/issues/7/comments"),
        1
    );
    assert_eq!(served.rt.state.issues.fields.comment.text, "");
    let checked = github
        .graphql_requests()
        .iter()
        .filter(|request| {
            // Which pull request the Landing's own branch has is asked apart, by its name.
            request.query.contains("statusCheckRollup") && !request.query.contains("pullRequests(")
        })
        .count();
    assert_eq!(checked, 1, "both issues name one, read of GitHub once");

    // The Landing is ready to begin from it, standing in the Repository's current worktree.
    push(&mut served, &inspector::item_key(&InspectorItem::Start));
    served.until("the Landing stands in the issue's Repository", |rt| {
        (said_by(rt, "landing-issue-words").as_deref() == Some("#7 Menu 7 wobbles")
            && rt.state.model.landing().new_worktree().is_none()
            && !rt.state.model.landing_is_resolving())
        .then_some(())
    });
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.until("the Agent is asked", |_| {
        server
            .prompts()
            .iter()
            .any(|prompt| prompt.contains("Work on #7: Menu 7 wobbles"))
            .then_some(())
    });
    let session = served.until("the Session stands open", |rt| {
        rt.state
            .model
            .open()
            .snapshot()
            .map(|snapshot| snapshot.session.id)
    });

    // Come back to, the issue names the Session begun from it.
    push(&mut served, ISSUES_BUTTON_KEY);
    push(&mut served, &row);
    let card = inspector::item_key(&InspectorItem::Session(
        shaman_protocol::SessionReference::new(shaman_protocol::Origin::Local, session),
    ));
    served.until("the Session linked to it is named", |rt| {
        within(rt, &card)
            .iter()
            .any(|drawn| drawn.text.as_deref() == Some("Started from this issue"))
            .then_some(())
    });
    served.close();
}
