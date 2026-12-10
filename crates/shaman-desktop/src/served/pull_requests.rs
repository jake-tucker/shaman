//! The work on pull requests against a real Server in this process whose GitHub is the suites' fake and whose Git is
//! real: what an Agent changed is committed, pushed and opened as a pull request, its hooks' words heard as they are
//! written; the pull request is watched and watched no more; and another is checked out and a Session begun on it, all
//! by what a reader presses and what the window draws.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::Method;
use rune::{Key, KeyEvent, Mods};
use serde_json::{Value, json};
use shaman::forge::{ForgeAccess, ForgeTimings};
use shaman::provider::ProviderEvent;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::pull_request_work::CONFIRMS_AFTER_MS;

use super::issues::fake_github::{FakeGithub, FakeResponse, Flavor, GraphqlField};
use super::issues::{git, push, write};
use super::{Scripted, Served, TestServer, runtime, say};
use crate::pr::{actions, band, checkout, links};
use crate::testing::{NOW, find, said_by, within};
use crate::window::SessionClock;

const ORIGIN_URL: &str = "https://github.com/me/widget.git";

fn spelled(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A clone of a bare repository GitHub's own address reaches, on a branch of its own, with hooks that say something;
/// the repository keeps pull request 7 as GitHub does.
struct Widget {
    _holder: tempfile::TempDir,
    root: PathBuf,
    main: PathBuf,
    origin: PathBuf,
}

impl Widget {
    fn new() -> Widget {
        let holder = tempfile::tempdir().expect("a directory for the repositories");
        let root = shaman::paths::canonical(holder.path()).expect("where it is");
        let (seed, origin, main) = (
            root.join("seed"),
            root.join("origin.git"),
            root.join("main"),
        );
        std::fs::create_dir_all(&seed).expect("make the first repository");
        git(&seed, &["init", "--quiet", "--initial-branch", "main"]);
        std::fs::write(seed.join("menu.rs"), "wobbly\n").expect("write a file");
        git(&seed, &["add", "menu.rs"]);
        git(&seed, &["commit", "--quiet", "-m", "begin the widget"]);
        git(
            &root,
            &[
                "clone",
                "--quiet",
                "--bare",
                &spelled(&seed),
                &spelled(&origin),
            ],
        );
        git(&seed, &["switch", "--quiet", "-c", "steady"]);
        std::fs::write(seed.join("band.rs"), "steady\n").expect("write a file");
        git(&seed, &["add", "band.rs"]);
        git(&seed, &["commit", "--quiet", "-m", "steady the band"]);
        for to in ["steady", "steady:refs/pull/7/head"] {
            git(&seed, &["push", "--quiet", &spelled(&origin), to]);
        }
        let stands_for = format!("url.{}.insteadOf={ORIGIN_URL}", spelled(&origin));
        git(
            &root,
            &[
                "-c",
                &stands_for,
                "clone",
                "--quiet",
                ORIGIN_URL,
                &spelled(&main),
            ],
        );
        let hooks = root.join("hooks");
        std::fs::create_dir_all(&hooks).expect("make the hooks' directory");
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", &spelled(&hooks)),
            (&format!("url.{}.insteadOf", spelled(&origin)), ORIGIN_URL),
        ] {
            git(&main, &["config", "--local", key, value]);
        }
        git(&main, &["checkout", "--quiet", "-b", "feature/fix"]);
        for (hook, says) in [
            ("pre-commit", "echo linting the menu"),
            ("pre-push", "echo testing the menu >&2"),
        ] {
            let path = hooks.join(hook);
            std::fs::write(&path, format!("#!/bin/sh\n{says}\n")).expect("write a hook");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .expect("let it run");
            }
        }
        Widget {
            _holder: holder,
            root,
            main,
            origin,
        }
    }

    fn says(&self, directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .output()
            .expect("run git");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }
}

/// Pull request `number`, open on `branch` of `origin`, as GraphQL answers it.
fn open_on(number: u64, branch: &str, head: &str) -> Value {
    json!({
        "number": number,
        "url": format!("https://github.com/me/widget/pull/{number}"),
        "title": if number == 7 { "Steady the band" } else { "As opened" },
        "body": "It wobbles.",
        "state": "OPEN",
        "isDraft": false,
        "headRefName": branch,
        "baseRefName": "main",
        "headRefOid": head,
        "additions": 1,
        "deletions": 0,
        "changedFiles": 1,
        "updatedAt": "2026-12-01T00:00:00Z",
        "mergeable": "MERGEABLE",
        "reviewDecision": null,
        "isCrossRepository": false,
        "maintainerCanModify": false,
        "author": { "login": "me" },
        "headRepository": { "nameWithOwner": "me/widget" },
        "headRepositoryOwner": { "login": "me" },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "PENDING" } } }] }
    })
}

/// Has `github` hold pull request 7, and open 131 where it is asked to: what this answers is what `feature/fix` then
/// has.
fn hold_pull_requests(github: &FakeGithub, head: String) -> Arc<Mutex<Option<Value>>> {
    let opened: Arc<Mutex<Option<Value>>> = Arc::default();
    github.on(
        Method::POST,
        "/repos/me/widget/pulls",
        FakeResponse::status(201).with_json(json!({
            "number": 131,
            "html_url": "https://github.com/me/widget/pull/131",
            "title": "As opened",
            "body": "",
            "state": "open",
            "draft": false,
            "head": {
                "ref": "feature/fix",
                "sha": "abc",
                "repo": { "full_name": "me/widget", "owner": { "login": "me" } },
            },
            "base": { "ref": "main" },
            "user": { "login": "me" },
            "additions": 1,
            "deletions": 0,
            "changed_files": 1,
            "updated_at": "2026-12-01T00:00:00Z",
            "maintainer_can_modify": false,
        })),
    );
    let held = Arc::clone(&opened);
    github.on_graphql_field("repository", move |field: &GraphqlField, variables| {
        let asked = |name: &str| variables.get(format!("{}_{name}", field.key()));
        let opened = held.lock().unwrap().clone();
        if asked("branch").and_then(Value::as_str).is_some() {
            return json!({ "pullRequests": {
                "nodes": opened.into_iter().collect::<Vec<_>>(),
            } });
        }
        let number = asked("number")
            .or_else(|| variables.get("number"))
            .and_then(Value::as_u64);
        json!({ "pullRequest": match number {
            Some(7) => Some(open_on(7, "steady", &head)),
            _ => opened,
        } })
    });
    opened
}

#[test]
fn what_is_changed_is_opened_as_a_pull_request_and_watched_and_another_checked_out_and_begun_on() {
    let tokio = runtime();
    let widget = Widget::new();
    let github = tokio.block_on(FakeGithub::start(Flavor::DotCom));
    let head = widget.says(&widget.origin, &["rev-parse", "refs/pull/7/head"]);
    let opened = hold_pull_requests(&github, head.clone());
    let forge = ForgeAccess::default()
        .for_loopback_fixtures()
        .with_origin("api.github.com", github.origin())
        .with_environment([("GH_TOKEN", "ghp_token")])
        .with_gh_program(std::env::temp_dir().join("shaman-desktop-pull-requests-no-gh"))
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
        "desktop-pull-requests",
        Arc::new(Scripted {
            offers_skills: true,
            ..Scripted::claude()
        }),
        true,
        move |_, timings| {
            // No Errand is answered here: each message is what Git says.
            *timings = std::mem::take(timings)
                .with_errand_timeout(Duration::from_millis(50))
                .with_worktree_naming_timeout(Duration::from_millis(50))
                .with_forge(forge);
        },
        None,
    ));
    let session = tokio.block_on(server.begin(&widget.main, "Steady the menu"));
    let mut served = Served::on(&server);
    let clock = Rc::new(Cell::new(NOW));
    let at = Rc::clone(&clock);
    served
        .rt
        .update(move |window, _| window.session_clock = SessionClock::at(at));

    // The Agent changes a file, and its Turn ends.
    push(&mut served, &format!("session-{session}"));
    let script = served.until("the Provider starts", |_| server.script());
    std::fs::write(widget.main.join("menu.rs"), "steady\n").expect("change a file");
    say(&script, [ProviderEvent::TurnCompleted]);
    served.until("the band says what the branch wants done", |rt| {
        (said_by(rt, "band-git-words").as_deref() == Some("Commit, push & PR")).then_some(())
    });
    assert!(find(&served.rt, band::LINKS_KEY).is_none());

    push(&mut served, band::GIT_ACT_KEY);
    served.until("what it would do is said whole", |rt| {
        within(rt, actions::PLAN_KEY)
            .iter()
            .any(|drawn| {
                drawn.text.as_deref()
                    == Some(
                        "This commits 1 file to feature/fix, pushes it and opens a pull request",
                    )
            })
            .then_some(())
    });
    // Its words come from Git, no Agent having answered.
    served.until("its message is written", |rt| {
        (!rt.state.pr.fields.message.text.is_empty()
            && !rt.state.pr.fields.title.text.is_empty()
            && find(rt, "git-message-note").is_some())
        .then_some(())
    });
    served.pump();
    clock.set(clock.get() + CONFIRMS_AFTER_MS);
    push(&mut served, actions::SUBMIT_KEY);
    served.until("it is committed, pushed and opened", |rt| {
        said_by(rt, actions::OUTCOME_KEY)
            .is_some_and(|said| said.contains("Opened #131: As opened"))
            .then_some(())
    });
    let output = said_by(&served.rt, actions::OUTPUT_KEY).expect("its hooks' words");
    for words in [
        "linting the menu",
        "The pre-commit hook passed",
        "testing the menu",
    ] {
        assert!(output.contains(words), "{words}: {output}");
    }
    assert_eq!(
        widget.says(&widget.origin, &["rev-parse", "refs/heads/feature/fix"]),
        widget.says(&widget.main, &["rev-parse", "HEAD"])
    );
    assert_eq!(widget.says(&widget.main, &["status", "--porcelain"]), "");
    assert_eq!(
        github.rest_calls_to(Method::POST, "/repos/me/widget/pulls"),
        1
    );
    *opened.lock().unwrap() = Some(open_on(131, "feature/fix", "abc"));
    push(&mut served, actions::DONE_KEY);

    // Opened from this Session, it is linked to it, and may be watched.
    served.until("the band says the pull request", |rt| {
        (said_by(rt, "band-links-number").as_deref() == Some("#131")).then_some(())
    });
    push(&mut served, band::LINKS_KEY);
    let card = |what: &str| format!("links-github.com/me/widget#131-{what}");
    push(&mut served, &card("watch"));
    served.until("it holds the Session monitoring", |rt| {
        said_by(rt, &card("standing"))
            .is_some_and(|said| said.starts_with("Holding"))
            .then_some(())
    });
    assert!(find(&served.rt, "band-links-watch").is_some());
    push(&mut served, &card("watch"));
    served.until("it is watched no more", |rt| {
        within(rt, &card("watch-bar"))
            .iter()
            .any(|drawn| drawn.text.as_deref() == Some("Not watched"))
            .then_some(())
    });
    assert!(find(&served.rt, links::POPOVER_KEY).is_some());
    served.rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    served.until("the list is shut", |rt| {
        find(rt, links::POPOVER_KEY).is_none().then_some(())
    });

    // Another, checked out into a Worktree of its own.
    served.rt.update(|window, tx| {
        window.run_command(SemanticCommandId::PullRequestCheckout, tx);
    });
    served.until("the dialog takes the keys", |rt| {
        find(rt, checkout::REFERENCE_KEY).map(|_| ())
    });
    write(&mut served, "#7");
    push(&mut served, checkout::SUBMIT_KEY);
    served.until("it is found", |rt| {
        (said_by(rt, "checkout-branches").as_deref() == Some("steady → main")).then_some(())
    });
    push(&mut served, checkout::SUBMIT_KEY);
    served.until("the Landing stands where it was checked out", |rt| {
        (said_by(rt, "landing-pull-request-words").as_deref() == Some("#7 · checkout")
            && rt.state.landing_wait().is_none()
            && rt
                .state
                .model
                .landing()
                .execution_directory()
                .is_some_and(|directory| directory != widget.main))
        .then_some(())
    });
    let directory = served
        .rt
        .state
        .model
        .landing()
        .execution_directory()
        .expect("where it was checked out")
        .to_owned();
    assert!(directory.starts_with(&widget.root) || directory.exists());
    assert_eq!(widget.says(&directory, &["rev-parse", "HEAD"]), head);
    served.rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    served.until("the Agent is asked", |_| {
        server
            .prompts()
            .iter()
            .any(|prompt| prompt.contains("Work on PR #7: Steady the band"))
            .then_some(())
    });
    served.until("the Session begun on it links it", |rt| {
        (rt.state
            .model
            .open()
            .snapshot()
            .is_some_and(|open| open.session.id != session)
            && said_by(rt, "band-links-number").as_deref() == Some("#7"))
        .then_some(())
    });
    served.close();
}
