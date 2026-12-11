//! Pull requests, issues, git actions, Watches and the Broker's Tools at once
//! (ADR-0109 to ADR-0112), as two people's machines have them: the `desk`,
//! whose Clients and Sidekick ask, paired with the `studio`, which Serves it
//! and does the work — each with a GitHub, a credential and a rate limit of
//! its own. What each part does alone its own suite says; here they are the
//! same Sessions, the same pull request and the same two tokens throughout,
//! and neither token is ever told anybody, logged, or written down but where
//! it was saved.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use eventsource_stream::Eventsource as _;
use futures_util::StreamExt as _;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Activity, AgentId, AgentIdentity, AgentSelection, FORGE_STATUS_PATH, ForgeStatus,
        GIT_ACTION_EVENT, GIT_STACKED_ACTIONS_PATH, GitActionEvent, GitActionEventKind,
        ISSUE_DETAIL_PATH, ISSUE_LIST_PATH, ISSUE_SAVED_VIEWS_PATH, ISSUE_SCOPES_PATH,
        IssueErrorKind, IssueLinkSource, IssueSavedView, ModelId, MoveOutcome, Outlook,
        PROTOCOL_VERSION, PromptId, ProviderId, PullRequestLinkSource, PullRequestState,
        PullRequestWatchUntil, SETTINGS_SNAPSHOT_EVENT, SessionError, SessionErrorCode, SessionId,
        SessionListItem, SessionListing, SessionSnapshot, SessionSummary, StackedGitActionStarted,
        WatchKind, WatchOutcomeStatus, WatchPullRequestAnswer, WorkspaceListing,
        git_stacked_action_events_path,
    },
    provider::{ProviderEvent, ProviderResumeState, Report},
    server::{ManualClock, ServerClock, ServerTimings},
};
use shaman_client_model::issues::{
    InboxRow, IssueFailure, IssuesAnswer, IssuesBrowser, IssuesRequest, IssuesResponse, ViewId,
};
use tokio::time::timeout;

use super::{
    broker::{HEAD, Hub, MERGE, WATCHES, WRITES, Widget, spelled, unquoted, well_formed},
    fixture::access_to,
    server::{Captured, files_holding},
    watches::{moment, pull_request},
};
use crate::{
    git_actions_integration::fixture::{Following, Ran, output},
    issues_integration::fixture::{is, issue, issue_node, repository},
    support::{
        PROGRESS_DEADLINE, begin_sidekick,
        broker::McpClient,
        fake_github::{FakeGithub, FakeResponse, Flavor, PNG},
        named_events,
        paired_servers::{HostedServer, REMOTE},
        provider::{ControlledProviderSession, StartRequest, TurnStart},
        test_stub::HookScenario,
    },
};

/// The desk's own, from its environment.
const DESK_TOKEN: &str = "ghp_desk0123456789abcdefghijklmnop";
/// The studio's, saved by its user in its settings.
const STUDIO_TOKEN: &str = "ghp_studio0123456789abcdefghijklmn";
/// How long apart the studio looks at the pull requests it watches.
const SWEEP: Duration = Duration::from_secs(2 * 60);

/// Everything anybody was told, and everything logged, from a test's start.
struct Heard {
    told: Mutex<String>,
    logged: Captured,
    _logging: tracing::subscriber::DefaultGuard,
}

impl Heard {
    fn hear(&self, said: &str) {
        let mut told = self.told.lock().unwrap();
        told.push_str(said);
        told.push('\n');
    }
}

/// The two paired Servers, what each reaches, and what was heard of them.
struct Paired {
    desk: HostedServer,
    studio: HostedServer,
    desk_github: FakeGithub,
    hub: Hub,
    /// The studio's clock, which a test moves; the desk keeps real time.
    clock: ServerClock,
    hand: ManualClock,
    widget: Widget,
    hooks: HookScenario,
    heard: Heard,
}

impl Paired {
    /// Pairs the two, the studio holding a token its user saved and `widget`'s
    /// clone of `acme/widget`.
    async fn start() -> Self {
        let (logged, logging) = Captured::begin();
        let heard = Heard {
            told: Mutex::default(),
            logged,
            _logging: logging,
        };
        let widget = Widget::new();
        let hooks = HookScenario::new();
        widget.configure("core.hooksPath", &spelled(&hooks.hooks_path()));
        let hub = Hub::start().await;
        let desk_github = desk_github().await;
        let (clock, hand) = ServerClock::manual();
        let timings = ServerTimings {
            sse_keepalive_interval: Duration::from_millis(50),
            remote_reach_timeout: PROGRESS_DEADLINE,
            ..ServerTimings::default()
        };
        let at_studio = access_to(&hub.fake, &[])
            .with_origin("github.com", hub.fake.origin())
            .with_origin("objects.githubusercontent.com", hub.storage.origin());
        let mut studio = HostedServer::start_with_git(
            "composite-studio",
            ServerTimings {
                clock: clock.clone(),
                ..timings.clone()
            }
            .with_provider_idle_shutdown(Duration::from_millis(50))
            .with_forge(at_studio),
            &widget.config,
        )
        .await;
        studio.runtime().declare_process_per_session();
        studio.serve().await;
        let desk = HostedServer::start(
            "composite-desk",
            timings.with_forge(access_to(&desk_github, &[("GH_TOKEN", DESK_TOKEN)])),
        )
        .await;
        desk.pair_with(&studio, REMOTE).await;
        let paired = Self {
            desk,
            studio,
            desk_github,
            hub,
            clock,
            hand,
            widget,
            hooks,
            heard,
        };
        let saved = paired
            .studio
            .ask(
                Method::PUT,
                "/v1/forge/hosts/github.com/token",
                Some(&json!({ "token": STUDIO_TOKEN })),
            )
            .await;
        let (status, saved) = paired.hears(saved).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        paired
    }

    /// What `answer` says, its headers heard with it.
    async fn hears(&self, answer: reqwest::Response) -> (StatusCode, String) {
        let status = answer.status();
        self.heard.hear(&format!("{:?}", answer.headers()));
        let said = answer.text().await.unwrap();
        self.heard.hear(&said);
        (status, said)
    }

    /// What the desk's Client is answered to `method` `path` by its own
    /// Server, or by `origin`'s through the Pairing.
    async fn asks(
        &self,
        origin: &Outlook,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let answer = match origin {
            Outlook::Local => self.desk.ask(method, path, body.as_ref()).await,
            Outlook::Remote(name) => {
                self.desk
                    .ask_remote(name, method, path, body.as_ref())
                    .await
            }
        };
        self.hears(answer).await
    }

    /// What the studio answers the desk's Client, decoded.
    async fn at_studio<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> T {
        let (status, said) = self.asks(&studio(), method.clone(), path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {said}");
        decoded(&said)
    }

    /// Opens each of `directories` at the desk, as its Client standing there
    /// does, which is how a Server comes to list one no Session works in.
    async fn opens<'a>(&self, directories: impl IntoIterator<Item = &'a PathBuf>) {
        for directory in directories {
            let asked = json!({ "path": directory });
            let path = "/v1/workspaces/resolve";
            let (status, said) = self
                .asks(&Outlook::Local, Method::POST, path, Some(asked))
                .await;
            assert_eq!(status, StatusCode::OK, "{said}");
        }
    }

    /// Begins a Session on the studio in `directory` from the desk, from the
    /// issues `linked` names.
    async fn begins(&self, directory: &Path, linked: Value) -> SessionSnapshot {
        self.at_studio(
            Method::POST,
            "/v1/sessions",
            Some(json!({
                "agent_selection": identity().selection,
                "execution_directory": { "path": directory },
                "prompt": { "id": PromptId::new(), "text": "Stop it", "skill_invocations": [] },
                "linked_issues": linked,
            })),
        )
        .await
    }

    /// The studio's Session `id` as the desk lists it, once it `stands` so.
    async fn listed_where(
        &self,
        id: SessionId,
        what: &str,
        stands: impl Fn(&SessionSummary) -> bool,
    ) -> SessionSummary {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                let listing: SessionListing =
                    self.at_studio(Method::GET, "/v1/sessions", None).await;
                let listed = listing.0.into_iter().find_map(|item| match item {
                    SessionListItem::Readable(listed) if listed.session.id == id => Some(*listed),
                    _ => None,
                });
                if let Some(listed) = listed.filter(&stands) {
                    return listed;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never: {what}"))
    }

    async fn snapshot(&self, id: SessionId) -> SessionSnapshot {
        self.at_studio(Method::GET, &format!("/v1/sessions/{id}"), None)
            .await
    }

    /// The studio's Provider started for a Session, where it was started, and
    /// the Turn it is started for.
    async fn woken(&mut self) -> (PathBuf, ControlledProviderSession, TurnStart) {
        let start = timeout(PROGRESS_DEADLINE, self.studio.provider.next_start())
            .await
            .expect("the studio's Provider is started");
        let directory = start.execution_directory().to_owned();
        let (connected, turn) = at_work(start).await;
        for report in turn.reports() {
            self.heard.hear(&report.to_string());
        }
        (directory, connected, turn)
    }

    /// Ends `turn`, and waits until the idle process is let go of.
    async fn finishes(
        &self,
        id: SessionId,
        mut connected: ControlledProviderSession,
        turn: TurnStart,
    ) {
        turn.succeed();
        connected.emit(ProviderEvent::TurnCompleted);
        self.listed_where(id, "the turn settles", |listed| {
            listed.session.working_since.is_none()
        })
        .await;
        timeout(PROGRESS_DEADLINE, connected.next_shutdown())
            .await
            .expect("the idle provider is let go");
    }

    /// The studio's Watch Outcomes in the Session `id`, as its Transcript
    /// holds them.
    async fn outcomes(&self, id: SessionId) -> Vec<(WatchOutcomeStatus, String)> {
        self.snapshot(id)
            .await
            .activities
            .into_iter()
            .filter_map(|activity| match activity {
                Activity::WatchOutcome {
                    status, summary, ..
                } => Some((status, summary.unwrap_or_default())),
                _ => None,
            })
            .collect()
    }

    /// Follows a git action on the studio from the desk.
    async fn follows(&self, action: &StackedGitActionStarted) -> Following {
        let path = git_stacked_action_events_path(action.action_id);
        let events = self.desk.ask_remote(REMOTE, Method::GET, &path, None).await;
        assert_eq!(events.status(), StatusCode::OK);
        let events = events
            .bytes_stream()
            .eventsource()
            .map(|event| event.expect("the studio tells the action to its end"));
        Following::of(named_events::<_, GitActionEvent>(
            Box::pin(events),
            GIT_ACTION_EVENT,
        ))
    }

    /// Answers everything `browser` asks, from the Server each ask names,
    /// until it has nothing more to ask.
    async fn answers(&self, browser: &mut IssuesBrowser) {
        loop {
            let asks = browser.take_asks();
            if asks.is_empty() {
                return;
            }
            for ask in asks {
                let result = self.carries_out(&ask.origin, ask.request).await;
                browser.take_answer(IssuesAnswer { id: ask.id, result });
            }
        }
    }

    async fn carries_out(
        &self,
        origin: &Outlook,
        request: IssuesRequest,
    ) -> Result<IssuesResponse, IssueFailure> {
        let (method, path, body) = match &request {
            IssuesRequest::Scopes => (Method::GET, ISSUE_SCOPES_PATH, None),
            IssuesRequest::Workspaces => (Method::GET, "/v1/workspaces", None),
            IssuesRequest::SavedViews => (Method::GET, ISSUE_SAVED_VIEWS_PATH, None),
            IssuesRequest::List(request) => (Method::POST, ISSUE_LIST_PATH, Some(json!(request))),
            IssuesRequest::Detail(request) => {
                (Method::POST, ISSUE_DETAIL_PATH, Some(json!(request)))
            }
            IssuesRequest::Speaks => return Ok(IssuesResponse::Speaks(Some(PROTOCOL_VERSION))),
            other => {
                return Err(IssueFailure::new(
                    None,
                    format!("not asked here: {other:?}"),
                ));
            }
        };
        let (status, said) = self.asks(origin, method, path, body).await;
        if !status.is_success() {
            let refused: SessionError = decoded(&said);
            return Err(IssueFailure::new(
                refused.issue.map(|kind| *kind),
                refused.message,
            ));
        }
        Ok(match request {
            IssuesRequest::Scopes => IssuesResponse::Scopes(decoded(&said)),
            IssuesRequest::Workspaces => {
                IssuesResponse::Workspaces(decoded::<WorkspaceListing>(&said).workspaces)
            }
            IssuesRequest::SavedViews => IssuesResponse::SavedViews(decoded(&said)),
            IssuesRequest::List(_) => IssuesResponse::List(decoded(&said)),
            _ => IssuesResponse::Detail(Box::new(decoded(&said))),
        })
    }

    /// Asserts that each GitHub was asked with its own Server's token alone,
    /// and that nobody was told either, nothing was logged of one, and none is
    /// on either machine's disk but where the studio's user saved it.
    async fn keeps_its_secrets(&self) {
        for server in [&self.desk, &self.studio] {
            // The Settings as a Client is sent them: as it connects, and in
            // answer to a change.
            let mut events = Box::pin(
                server
                    .ask(Method::GET, "/v1/events", None)
                    .await
                    .bytes_stream()
                    .eventsource(),
            );
            timeout(PROGRESS_DEADLINE, async {
                loop {
                    let event = events.next().await.expect("it goes on").unwrap();
                    self.heard.hear(&event.data);
                    if event.event == SETTINGS_SNAPSHOT_EVENT {
                        return;
                    }
                }
            })
            .await
            .expect("a Client is sent the Settings");
            let change = json!({ "setting": "server_description", "value": "composite" });
            for (method, path, body) in [
                (Method::POST, "/v1/settings", Some(&change)),
                (Method::GET, "/v1/forge/hosts", None),
                (Method::GET, FORGE_STATUS_PATH, None),
            ] {
                let (status, said) = self.hears(server.ask(method, path, body).await).await;
                assert!(status.is_success(), "{path}: {said}");
            }
        }
        for (github, own) in [
            (&self.desk_github, DESK_TOKEN),
            (&self.hub.fake, STUDIO_TOKEN),
        ] {
            let sent = github.authorizations();
            assert!(!sent.is_empty());
            let own = format!("Bearer {own}");
            assert!(sent.iter().all(|sent| sent.as_deref() == Some(&own)));
        }
        self.hub.storage.assert_no_authorization();

        let told = self.heard.told.lock().unwrap().clone();
        let logged = self.heard.logged.text();
        assert!(told.contains("octo") && !logged.is_empty());
        let mut kept = Vec::new();
        for secret in [DESK_TOKEN, STUDIO_TOKEN] {
            for (what, said) in [("told somebody", &told), ("logged", &logged)] {
                if let Some(at) = said.find(secret) {
                    let around = said[..at].chars().rev().take(300).collect::<Vec<_>>();
                    panic!(
                        "a token was {what}, after: {}",
                        around.iter().rev().collect::<String>()
                    );
                }
            }
            for root in [
                self.desk.state_base(),
                self.desk.config_root(),
                self.studio.state_base(),
                self.studio.config_root(),
                self.widget.main.parent().unwrap(),
            ] {
                kept.extend(files_holding(root, secret));
            }
        }
        let [kept] = &kept[..] else {
            panic!("a token is kept but where it was saved: {kept:?}");
        };
        assert!(Path::new(kept).starts_with(self.studio.state_base()));
        assert!(kept.contains("ai.shaman.github-token"), "{kept}");
    }

    async fn stop(self) {
        self.desk.shutdown().await;
        self.studio.shutdown().await;
    }
}

fn studio() -> Outlook {
    Outlook::Remote(REMOTE.to_owned())
}

#[track_caller]
fn decoded<T: DeserializeOwned>(said: &str) -> T {
    serde_json::from_str(said).unwrap_or_else(|error| panic!("{error}: {said}"))
}

/// The Agent both Servers' Providers run.
fn identity() -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new("agent"),
        selection: AgentSelection {
            provider: ProviderId::new("claude"),
            model: ModelId::new("haiku"),
            options: Vec::new(),
        },
    }
}

async fn at_work(start: StartRequest) -> (ControlledProviderSession, TurnStart) {
    let resume = ProviderResumeState::new(json!({ "conversation": "kept" }));
    let mut connected = start.succeed_with_resume(identity(), Some(resume));
    let turn = timeout(PROGRESS_DEADLINE, connected.next_turn())
        .await
        .expect("a turn begins");
    (connected, turn)
}

/// Has `github` answer each search for issues with those of `issues` in a
/// repository it searches.
fn lists(github: &FakeGithub, issues: &'static [(&'static str, u64)]) {
    github.on_graphql_request(move |request| {
        is(request, "IssueSearch").then(|| {
            let query = request.variables["query"].as_str().unwrap_or_default();
            let found = issues
                .iter()
                .filter(|(name, _)| query.contains(&format!("repo:{name}")))
                .map(|(name, number)| issue_node(name, *number, "OPEN", None))
                .collect::<Vec<_>>();
            FakeResponse::graphql_data(json!({
                "viewer": { "login": "octocat" },
                "search": { "pageInfo": { "hasNextPage": false, "endCursor": null },
                            "nodes": found },
            }))
        })
    });
}

/// GitHub as the desk's own token sees it: `acme/widget`, which the studio
/// works on too, and `acme/notes`.
async fn desk_github() -> FakeGithub {
    let github = FakeGithub::start(Flavor::DotCom).await;
    github.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    github.on_graphql_field("repository", |field, variables| {
        let of = |name: &str| variables[format!("{}_{name}", field.key())].clone();
        json!({
            "nameWithOwner": format!("{}/{}", of("owner").as_str().unwrap_or_default(),
                                     of("name").as_str().unwrap_or_default()),
            "hasIssuesEnabled": true,
        })
    });
    lists(&github, &[("acme/widget", 12), ("acme/notes", 3)]);
    github.reject_planning_statuses();
    github
}

/// Where each row of the inbox is read, by repository and number.
fn shown(rows: &[InboxRow]) -> Vec<(Option<String>, String)> {
    let mut shown = rows
        .iter()
        .map(|row| {
            let issue = &row.at.issue;
            (
                row.at.origin.remote_name().map(str::to_owned),
                format!("{}#{}", issue.scope, issue.key),
            )
        })
        .collect::<Vec<_>>();
    shown.sort();
    shown
}

fn at(origin: Option<&str>, issue: &str) -> (Option<String>, String) {
    (origin.map(str::to_owned), issue.to_owned())
}

/// Each Server reads GitHub as its own user, and the desk's Client lists both
/// as one; what the studio's user set up is none of the desk's to change, and
/// one's rate limit spent is nothing to the other.
#[tokio::test]
async fn two_servers_issues_are_one_list_and_each_ones_github_is_its_own() {
    let mut paired = Paired::start().await;
    lists(&paired.hub.fake, &[("acme/widget", 12), ("acme/gears", 4)]);
    let [widget, notes] = ["widget", "notes"].map(|name| {
        let directory = paired.desk.workspace().join(name);
        let origin = format!("https://github.com/acme/{name}.git");
        repository(&directory, "unused", &[("origin", &origin)]);
        directory
    });
    paired.opens([&widget, &notes]).await;
    let gears = paired.studio.workspace().join("gears");
    let origin = "https://github.com/acme/gears.git";
    repository(&gears, "unused", &[("origin", origin)]);
    let main = paired.widget.main.clone();
    let mut connections = Vec::new();
    let mut gears_is = None;
    for directory in [&main, &gears] {
        let begun = paired.begins(directory, json!([])).await;
        gears_is = Some(begun.session.workspace.id);
        connections.push(paired.woken().await);
    }

    // Everywhere, an issue both can read is listed once, as the desk reads
    // it.
    let mut browser = IssuesBrowser::default();
    browser.arrive([REMOTE.to_owned()]);
    paired.answers(&mut browser).await;
    assert!(browser.banners().is_empty(), "{:?}", browser.banners());
    assert_eq!(
        shown(&browser.rows()),
        [
            at(None, "acme/notes#3"),
            at(None, "acme/widget#12"),
            at(Some(REMOTE), "acme/gears#4"),
        ]
    );

    // A Saved View the desk keeps leaves out a Workspace of the studio's,
    // through a restart of the desk.
    let (status, view) = paired
        .asks(
            &Outlook::Local,
            Method::POST,
            ISSUE_SAVED_VIEWS_PATH,
            Some(json!({
                "name": "No gears",
                "hide_workspaces": [{ "origin": REMOTE, "workspace_id": gears_is }],
            })),
        )
        .await;
    assert!(status.is_success(), "{view}");
    let view: IssueSavedView = decoded(&view);
    paired.desk = paired.desk.restart().await;
    paired.opens([&widget, &notes]).await;
    browser.reread();
    paired.answers(&mut browser).await;
    browser.apply_view(&ViewId::Saved(view.id));
    paired.answers(&mut browser).await;
    assert_eq!(
        shown(&browser.rows()),
        [at(None, "acme/notes#3"), at(None, "acme/widget#12")]
    );

    // The desk is told whom the studio's GitHub takes it for and nothing of
    // how, and may change none of it.
    let standing: ForgeStatus = paired.at_studio(Method::GET, FORGE_STATUS_PATH, None).await;
    assert_eq!(standing.hosts[0].viewer_login.as_deref(), Some("me"));
    let before = paired.hub.fake.requests().len();
    let planted = json!({ "token": DESK_TOKEN });
    for (method, path, body) in [
        (Method::GET, "/v1/forge/hosts", None),
        (
            Method::PUT,
            "/v1/forge/hosts/github.com",
            Some(json!({ "enabled": false })),
        ),
        (Method::DELETE, "/v1/forge/hosts/github.com", None),
        (Method::POST, "/v1/forge/hosts/github.com/recheck", None),
        (
            Method::POST,
            "/v1/forge/hosts/github.com/token/check",
            Some(planted.clone()),
        ),
        (
            Method::PUT,
            "/v1/forge/hosts/github.com/token",
            Some(planted),
        ),
        (Method::DELETE, "/v1/forge/hosts/github.com/token", None),
    ] {
        let (status, said) = paired.asks(&studio(), method.clone(), path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {said}");
    }
    assert_eq!(paired.hub.fake.requests().len(), before);

    // A private repository's image is fetched as the studio's user, and the
    // storage it is kept in is told nothing of them.
    paired.hub.fake.on_path(
        Method::GET,
        "/user-attachments/assets/wobble",
        FakeResponse::redirect("https://objects.githubusercontent.com/o/wobble?X-Amz-Signature=1"),
    );
    paired
        .hub
        .storage
        .on_path(Method::GET, "/o/wobble", FakeResponse::png());
    let image = paired
        .desk
        .ask_remote(
            REMOTE,
            Method::GET,
            "/v1/forge/media?url=https%3A%2F%2Fgithub.com%2Fuser-attachments%2Fassets%2Fwobble",
            None,
        )
        .await;
    assert_eq!(image.status(), StatusCode::OK);
    assert_eq!(image.bytes().await.unwrap().as_ref(), PNG);
    let stored = paired.hub.storage.requests_to_path("/o/wobble");
    assert_eq!(stored.len(), 1);

    // What GitHub refuses the studio with says nothing of its token, though
    // GitHub's own words should.
    paired.hub.fake.on_graphql_request(|request| {
        is(request, "IssueDetail").then(|| {
            FakeResponse::status(403).with_json(json!({
                "message": format!("Resource not accessible by {STUDIO_TOKEN}"),
            }))
        })
    });
    let gears_issue = json!({ "issue": issue("acme/gears", 4) });
    let (status, refused) = paired
        .asks(
            &studio(),
            Method::POST,
            ISSUE_DETAIL_PATH,
            Some(gears_issue),
        )
        .await;
    assert!(!status.is_success());
    let refused: SessionError = decoded(&refused);
    assert_eq!(refused.code, SessionErrorCode::IssueRefused);
    assert_eq!(refused.issue.as_deref(), Some(&IssueErrorKind::Forbidden));

    // The studio's rate limit spent, the desk goes on reading with its own.
    paired
        .hub
        .fake
        .on_graphql_request(|_| Some(FakeResponse::too_many_requests(3600)));
    let spent = paired.hub.fake.requests().len();
    let desk_asked = paired.desk_github.requests().len();
    let listing = json!({ "page_size": 7 });
    for (origin, limited) in [(studio(), true), (Outlook::Local, false)] {
        let (_, said) = paired
            .asks(
                &origin,
                Method::POST,
                ISSUE_LIST_PATH,
                Some(listing.clone()),
            )
            .await;
        assert_eq!(said.contains("rate_limited"), limited, "{said}");
        let (_, standing) = paired
            .asks(&origin, Method::GET, FORGE_STATUS_PATH, None)
            .await;
        let standing: ForgeStatus = decoded(&standing);
        assert_eq!(standing.hosts[0].rate_limited_until.is_some(), limited);
    }
    assert!(paired.hub.fake.requests().len() > spent);
    assert!(paired.desk_github.requests().len() > desk_asked);

    paired.keeps_its_secrets().await;
    drop(connections);
    paired.stop().await;
}

/// One piece of work from the issue it begins at to its pull request's merge,
/// all of it the studio's and all of it led from the desk.
#[tokio::test]
async fn work_on_a_remote_is_led_from_an_issue_to_its_merge() {
    let mut paired = Paired::start().await;
    paired
        .hub
        .stands(|world| world.issue_body = "wobble ".repeat(3000));
    let main = paired.widget.main.clone();

    // The Agent is told what the issue says, 8 KiB of it, ahead of the user's
    // words, which stand in the Transcript as they were typed.
    let begun = paired
        .begins(&main, json!([{ "issue": issue("acme/widget", 12) }]))
        .await;
    let id = begun.session.id;
    assert_eq!(begun.linked_issues[0].title, "It wobbles");
    let (_, connected, turn) = paired.woken().await;
    assert_eq!(turn.prompt(), "Stop it");
    let [Report::IssueContext(context)] = turn.reports() else {
        panic!("the first turn is told of its issue: {:?}", turn.reports());
    };
    let carried = context.to_string().matches("wobble ").count() * "wobble ".len();
    assert!((8180..=8192).contains(&carried), "{carried}");
    let transcript = paired.snapshot(id).await;
    assert_eq!(transcript.prompts.len(), 1);
    assert_eq!(transcript.prompts[0].text, "Stop it");
    assert!(!json!(transcript).to_string().contains("wobble wobble"));
    std::fs::write(main.join("steady.txt"), "steady\n").unwrap();
    paired.finishes(id, connected, turn).await;

    // What it changed is committed, pushed and opened in one action, its hooks
    // heard at the desk as they run, and a token one prints withheld.
    paired.hub.stands(|world| {
        world.checks = vec![("test", None, 101, 1)];
    });
    paired
        .hooks
        .steps("pre-commit", &["out looking it over", "wait looked"]);
    paired.hooks.steps(
        "pre-push",
        &[&format!("err pushing as {STUDIO_TOKEN}"), "out all well"],
    );
    let before = paired.widget.git(&main, &["rev-parse", "HEAD"]);
    let action: StackedGitActionStarted = paired
        .at_studio(
            Method::POST,
            GIT_STACKED_ACTIONS_PATH,
            Some(json!({
                "directory": main, "action": "commit_push_pr", "session_id": id,
                "commit_message": "Steady the widget", "pr_title": "Steady the widget",
                "pr_body": "It wobbled.",
            })),
        )
        .await;
    let mut following = paired.follows(&action).await;
    let running = following
        .until(|event| matches!(event, GitActionEventKind::HookOutput { .. }))
        .await;
    assert_eq!(output(&running), ["looking it over"]);
    assert_eq!(paired.widget.git(&main, &["rev-parse", "HEAD"]), before);
    paired.hooks.touch("looked");
    let ran: Ran = following.through().await;
    paired.heard.hear(&json!(ran.events).to_string());
    let hooks_said = ran.output();
    assert_eq!(hooks_said.len(), 2, "{hooks_said:?}");
    assert!(hooks_said.iter().any(|line| line == "pushing as ***"));
    let opened = ran.finished().pr.expect("it opened a pull request");
    assert!(opened.linked && !opened.already_open);
    assert_eq!(opened.pull_request.number, 7);
    assert_eq!(paired.widget.pushed(), ["fix", "main"]);
    let asked = paired.hub.body_of(Method::POST, "/repos/acme/widget/pulls");
    assert_eq!(
        (&asked["title"], &asked["head"]),
        (&json!("Steady the widget"), &json!("fix"))
    );
    paired.hub.stands(|world| world.branch_has_one = true);

    // Watched until its checks finish, it holds the Session Monitoring with no
    // process kept for it.
    let watch = format!("/v1/sessions/{id}/pull-requests/watch");
    let _: WatchPullRequestAnswer = paired
        .at_studio(
            Method::PUT,
            &watch,
            Some(json!({ "pull_request": pull_request(7), "until": "checks" })),
        )
        .await;
    let monitoring = paired
        .listed_where(id, "its checks hold it", |listed| {
            listed.session.monitoring_since.is_some()
                && listed.linked_pull_requests[0]
                    .watch
                    .is_some_and(|watch| watch.checks_pending == Some(true))
        })
        .await;
    let held = monitoring.linked_pull_requests[0].watch.unwrap();
    assert_eq!(
        (held.until, held.holding),
        (PullRequestWatchUntil::Checks, true)
    );
    assert_eq!(
        paired.snapshot(id).await.watches[0].kind,
        WatchKind::PullRequest
    );

    // CI fails, and then a reviewer remarks on it: each starts the Provider
    // again, and once the checks are done the Session waits on nothing.
    paired
        .hub
        .stands(|world| world.checks = vec![("test", Some("FAILURE"), 101, 1)]);
    paired.hand.advance(SWEEP);
    let (_, connected, turn) = paired.woken().await;
    assert!(!turn.has_prompt());
    let [Report::PullRequestWatch(failed)] = turn.reports() else {
        panic!("it is told of its pull request: {:?}", turn.reports());
    };
    assert!(
        failed.to_string().contains("- Checks failed on "),
        "{failed}"
    );
    paired.finishes(id, connected, turn).await;
    let quiet = paired
        .listed_where(id, "it waits on nothing", |listed| {
            listed.session.monitoring_since.is_none()
        })
        .await;
    let watched = quiet.linked_pull_requests[0].watch;
    assert!(watched.is_some_and(|watch| !watch.holding), "{watched:?}");
    let said_at = moment(paired.clock.now().0 / 1000 + 1);
    paired.hub.stands(|world| {
        world
            .remarks
            .push(("octo", "Steady it <b>here</b> too.", said_at));
    });
    paired.hand.advance(SWEEP);
    let (_, connected, turn) = paired.woken().await;
    let [Report::PullRequestWatch(remarked)] = turn.reports() else {
        panic!("it is told of the remark: {:?}", turn.reports());
    };
    assert!(
        remarked.to_string().contains("Steady it here too."),
        "{remarked}"
    );
    paired.finishes(id, connected, turn).await;
    let outcomes = paired.outcomes(id).await;
    assert_eq!(
        outcomes
            .iter()
            .map(|(status, _)| *status)
            .collect::<Vec<_>>(),
        [WatchOutcomeStatus::Failed, WatchOutcomeStatus::Updated],
        "{outcomes:?}"
    );

    // The desk's Sidekick looks into both at the studio, and may change
    // nothing there.
    let client = ManagedClient::connect(
        ManagedClientConfig::new(paired.desk.state_base(), "composite-desk").unwrap(),
    )
    .await
    .unwrap();
    begin_sidekick(&client).await;
    let start = timeout(PROGRESS_DEADLINE, paired.desk.provider.next_start())
        .await
        .expect("the Sidekick's Provider is started");
    let mut sidekick = McpClient::handed(start.broker().expect("handed the Broker"));
    let _sidekick = at_work(start).await;
    paired.hub.fake.on(
        Method::GET,
        "/repos/acme/widget/actions/jobs/101/logs",
        FakeResponse::bytes("text/plain", format!("it wobbled as {STUDIO_TOKEN}\n")),
    );
    let mut answer = async |tool: &str, arguments: Value| {
        let answered = sidekick
            .observe_tool(tool, arguments, None, None)
            .await
            .answer(tool);
        paired.heard.hear(&answered.to_string());
        answered
    };
    let read = answer(
        "read_pull_request",
        json!({ "repository": "acme/widget", "number": 7, "origin": REMOTE,
                "include": ["checks", "threads"] }),
    )
    .await;
    assert_eq!(read["head_sha"], HEAD);
    assert_eq!(read["checks"]["failed"], 1);
    let remark = read["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|thread| unquoted(&thread["comments"][0]["body"]))
        .any(|said| said.contains("too."));
    assert!(remark, "{read}");
    let logs = answer(
        "read_ci_logs",
        json!({ "repository": "acme/widget", "number": 7, "check": "test", "origin": REMOTE }),
    )
    .await;
    let log = logs["checks"][0]["log"].as_str().unwrap();
    assert!(log.contains("it wobbled as [credential withheld]"), "{log}");
    let listed = answer("list_sessions", json!({ "origin": REMOTE })).await;
    assert_eq!(
        listed["sessions"][0]["linked_pull_requests"][0]["key"],
        "acme/widget#7"
    );
    for tool in WRITES.iter().chain(&MERGE).chain(&WATCHES) {
        let mut arguments = well_formed(tool, "acme/widget");
        arguments["origin"] = json!(REMOTE);
        let refused = sidekick.call_tool_raw(tool, arguments).await;
        paired.heard.hear(&refused.to_string());
        assert!(refused.get("error").is_some(), "{tool}: {refused}");
    }
    assert_eq!(
        paired.hub.changes(),
        ["POST /repos/acme/widget/pulls"],
        "what the action opened is all that was changed"
    );

    // Moved into another Worktree and its Server started again, the Session
    // keeps its issue, its pull request and the Watch of it.
    let aside = main.with_file_name("aside");
    let spelled_aside = spelled(&aside);
    paired.widget.git(
        &main,
        &["worktree", "add", "--quiet", "-b", "aside", &spelled_aside],
    );
    let moved: MoveOutcome = paired
        .at_studio(
            Method::POST,
            &format!("/v1/sessions/{id}/move"),
            Some(json!({ "destination": { "kind": "directory", "path": aside } })),
        )
        .await;
    assert!(matches!(moved, MoveOutcome::Moved { .. }), "{moved:?}");
    let links = |listed: &SessionSummary| {
        (
            listed
                .linked_issues
                .iter()
                .map(|link| (link.display_key.clone(), link.source))
                .collect::<Vec<_>>(),
            listed
                .linked_pull_requests
                .iter()
                .map(|link| {
                    let until = link.watch.map(|watch| (watch.until, watch.started_at));
                    (link.pull_request.number, link.source, until)
                })
                .collect::<Vec<_>>(),
        )
    };
    let expected = (
        vec![("#12".to_owned(), IssueLinkSource::Created)],
        vec![(
            7,
            PullRequestLinkSource::Created,
            Some((PullRequestWatchUntil::Checks, held.started_at)),
        )],
    );
    let listed = paired.listed_where(id, "it is listed", |_| true).await;
    assert_eq!(links(&listed), expected);
    paired.studio = paired.studio.restart().await;
    paired.studio.runtime().declare_process_per_session();
    let listed = paired.listed_where(id, "it is listed", |_| true).await;
    assert_eq!(links(&listed), expected);

    // Merged, its Agent is started where it works now to be told so, and the
    // Watch is over.
    paired.hub.stands(|world| world.state = "MERGED");
    paired.hand.advance(SWEEP);
    let (directory, connected, turn) = paired.woken().await;
    assert_eq!(directory, aside);
    let told = turn.reports().iter().map(ToString::to_string);
    let told = told.collect::<Vec<_>>().join("\n");
    assert!(told.contains("so Shaman stopped watching it"), "{told}");
    paired.finishes(id, connected, turn).await;
    let done = paired.listed_where(id, "it is listed", |_| true).await;
    assert_eq!(done.linked_pull_requests[0].watch, None);
    assert_eq!(
        done.linked_pull_requests[0]
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.state),
        Some(PullRequestState::Merged)
    );
    assert_eq!(
        paired.outcomes(id).await.last().map(|(status, _)| *status),
        Some(WatchOutcomeStatus::Completed)
    );

    paired.keeps_its_secrets().await;
    drop(client);
    paired.stop().await;
}
