//! A Session's work on pull requests end to end: the TUI's own run loop over
//! a Server in process whose GitHub is the suites' fake and whose Git is real,
//! driven by the keys a reader presses and read by the frames it draws.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use crossterm::event::{KeyCode, KeyModifiers};
use reqwest::Method;
use shaman::{
    forge::{ForgeAccess, ForgeTimings},
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{LandingChoice, SessionTimestamp},
    server::ServerTimings,
    tui::{Application, HeadlessRun, TerminalFacts},
};
use shaman_client_model::pull_request_work::CONFIRMS_AFTER_MS;

use crate::{
    github::git_actions::{ORIGIN_URL, UserClone, open_on, opens, spelled},
    support::{
        fake_github::{FakeGithub, Flavor},
        paired_servers::HostedServer,
    },
    tui_rendering::{
        deadlines::PROGRESS_DEADLINE,
        issues_served::{Reader, identity, opus},
    },
};

const CHANNEL: &str = "tui-pull-requests";

#[tokio::test(flavor = "multi_thread")]
async fn what_is_changed_is_committed_pushed_and_opened_and_its_pull_request_watched() {
    let github = FakeGithub::start(Flavor::DotCom).await;
    let open = opens(&github, 131);
    let clone = UserClone::new();
    clone.configure_locally();
    // The Server's Git reaches `origin` by GitHub's own address, as the
    // clone's does.
    clone.git(
        &clone.main,
        &[
            "config",
            "--local",
            &format!("url.{}.insteadOf", spelled(&clone.origin)),
            ORIGIN_URL,
        ],
    );
    clone.git(&clone.main, &["checkout", "--quiet", "-b", "feature/fix"]);
    clone.sh_hook("pre-commit", "echo linting the menu");
    clone.sh_hook("pre-push", "echo testing the menu >&2");

    let mut server = HostedServer::start(
        CHANNEL,
        ServerTimings {
            sse_keepalive_interval: Duration::from_millis(50),
            ..ServerTimings::default()
        }
        // No Errand is answered here: each message is what Git says.
        .with_errand_timeout(Duration::from_millis(50))
        .with_worktree_naming_timeout(Duration::from_millis(50))
        .with_forge(
            ForgeAccess::default()
                .for_loopback_fixtures()
                .with_origin("api.github.com", github.origin())
                .with_environment([("GH_TOKEN", "ghp_token")])
                .with_gh_program(std::env::temp_dir().join("shaman-tui-pull-requests-no-gh"))
                .with_timings(ForgeTimings {
                    secret_store_timeout: Duration::from_millis(200),
                    ..ForgeTimings::default()
                }),
        ),
    )
    .await;
    let connect = || {
        ManagedClient::connect(
            ManagedClientConfig::new(server.state_base(), CHANNEL)
                .expect("configure the Client")
                .with_startup_timeout(PROGRESS_DEADLINE),
        )
    };
    connect()
        .await
        .expect("attach a Client")
        .remember_landing_choice(&LandingChoice::AgentSelection(opus()))
        .await
        .expect("choose the agent");
    let client = connect().await.expect("attach the Client");
    let elapsed = Arc::new(AtomicU64::new(0));
    let ahead = Arc::clone(&elapsed);
    let application =
        Application::new(&clone.main, TerminalFacts::default()).with_session_clock(move || {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the clock is past 1970");
            let now = u64::try_from(now.as_millis()).expect("it fits");
            SessionTimestamp(now + ahead.load(Ordering::SeqCst))
        });
    let mut reader = Reader(HeadlessRun::new(application, client));
    reader.sees(&["Onboarding"]).await;
    reader.press(KeyCode::Esc, KeyModifiers::NONE);
    reader.sees(&["Connected", "feature/fix"]).await;

    // An agent changes a file, and its turn ends.
    reader.write("Steady the menu");
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    let started = reader.waiting_on(server.provider.next_start()).await;
    let mut session = started.succeed(identity());
    let turn = reader.waiting_on(session.next_turn()).await;
    clone.write("menu.rs", "steady");
    turn.succeed();
    session.emit(shaman::provider::ProviderEvent::TurnCompleted);
    // Between the Sidebar and the Aside the header has no room to say what the
    // branch wants done: the Sidebar takes the keys, and then is hidden.
    reader.press(KeyCode::Char('b'), KeyModifiers::CONTROL);
    reader.press(KeyCode::Char('b'), KeyModifiers::CONTROL);
    // What the branch wants done is known once its turn is over.
    reader.sees(&["feature/fix", "[Commit, push & PR ▾]"]).await;

    reader.press(KeyCode::Char('x'), KeyModifiers::CONTROL);
    reader.press(KeyCode::Char('c'), KeyModifiers::NONE);
    reader
        .sees(&[
            "Git actions · feature/fix",
            "Files: all changes (1)",
            "This says only what Git does of the change",
            "menu.rs",
        ])
        .await;
    reader.press(KeyCode::Char('e'), KeyModifiers::NONE);
    reader.press(KeyCode::Home, KeyModifiers::NONE);
    reader.write("fix: ");
    reader.press(KeyCode::Char('s'), KeyModifiers::CONTROL);
    *open.lock().unwrap() = None;
    // The reader reads what it does before they confirm it, which is said for
    // good once every word of it is written.
    reader
        .sees_without(&["Enter commit, push & PR", "(yours)"], &["Writing…"])
        .await;
    elapsed.fetch_add(CONFIRMS_AFTER_MS, Ordering::SeqCst);
    reader.press(KeyCode::Enter, KeyModifiers::NONE);
    reader
        .sees(&[
            "✓ Commit → ✓ Push → ✓ Create PR",
            "linting the menu",
            "The pre-commit hook passed",
            "testing the menu",
            "Pushed to feature/fix on origin",
            "Opened #131: As opened",
        ])
        .await;
    assert_eq!(clone.published("feature/fix"), Some(clone.head()));
    assert_eq!(clone.committed(), ["menu.rs"]);
    assert!(
        clone
            .git(&clone.main, &["log", "-1", "--format=%s"])
            .starts_with("fix: ")
    );
    assert_eq!(
        github.rest_calls_to(Method::POST, "/repos/me/widget/pulls"),
        1
    );
    *open.lock().unwrap() = Some(open_on(131, "feature/fix"));

    // Opened from this Session, it is linked to it, and may be watched.
    reader.press(KeyCode::Esc, KeyModifiers::NONE);
    reader.sees(&["● #131"]).await;
    reader.press(KeyCode::Char('x'), KeyModifiers::CONTROL);
    reader.press(KeyCode::Char('k'), KeyModifiers::NONE);
    reader
        .sees(&["Links and watches", "opened here", "Not watched"])
        .await;
    reader.press(KeyCode::Char('w'), KeyModifiers::NONE);
    reader
        .sees(&["Watching · holding", "[w] Stop watching"])
        .await;
    reader.press(KeyCode::Char('w'), KeyModifiers::NONE);
    reader.sees(&["Not watched", "[w] Watch"]).await;
    reader.press(KeyCode::Esc, KeyModifiers::NONE);
    reader.sees(&["● #131"]).await;
}
