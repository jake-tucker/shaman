//! Pull requests, issues, git actions, Watches and the Broker's Tools at once
//! (ADR-0109 to ADR-0112), as two people's machines have them: the `desk`,
//! whose Clients and Sidekick ask, paired with the `studio`, which Serves it
//! and does the work — each with a GitHub, a credential and a rate limit of
//! its own. What each part does alone its own suite says; here they are the
//! same Sessions, the same pull request and the same two tokens throughout,
//! and neither token is ever told anybody, logged, or written down but where
//! it was saved.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use eventsource_stream::Eventsource as _;
use futures_util::StreamExt as _;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Activity, AgentId, AgentIdentity, AgentSelection, FORGE_STATUS_PATH, ForgeErrorKind,
        ForgeStatus, GIT_ACTION_EVENT, GIT_CHECKOUT_PR_PATH, GIT_RESOLVE_PR_PATH,
        GIT_STACKED_ACTIONS_PATH, GitActionEvent, GitActionEventKind, GitHookStream,
        ISSUE_COMMENTS_PATH, ISSUE_DETAIL_PATH, ISSUE_LIST_PATH, ISSUE_SAVED_VIEWS_PATH,
        ISSUE_SCOPES_PATH, IssueDetail, IssueErrorKind, IssueLinkSource, IssueSavedView, ModelId,
        MoveOutcome, Outlook, PROTOCOL_VERSION, PromptId, ProviderId, PullRequestCheckout,
        PullRequestLinkSource, PullRequestState, PullRequestWatchUntil, ResolvedPullRequest,
        SETTINGS_SNAPSHOT_EVENT, SessionError, SessionErrorCode, SessionId, SessionListItem,
        SessionListing, SessionSnapshot, SessionSummary, StackedGitActionStarted, WatchKind,
        WatchOutcomeStatus, WatchPullRequestAnswer, WorkspaceListing,
        git_stacked_action_events_path, token_hint,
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
    server::files_holding,
    watches::{SWEEP, moment},
};
use crate::{
    github::{
        git_actions::{Following, Ran},
        issues::{detail_answer, is, issue, issue_node, repository},
        widget::pull_request,
    },
    support::{
        PROGRESS_DEADLINE, begin_sidekick,
        broker::McpClient,
        fake_github::{FakeGithub, FakeResponse, Flavor, PNG},
        log::CapturedLog,
        named_events,
        paired_servers::{HostedServer, REMOTE},
        provider::{ControlledProviderSession, StartRequest, TurnStart},
        test_stub::HookScenario,
    },
};

/// The desk's own, from its environment.
const DESK_TOKEN: &str = "ghp_Dk7qV2mZx9RtLw4HsPfN8cYbJ3gUeA1o6TiK";
/// The studio's, saved by its user in its settings: of the kind GitHub made
/// before its tokens said what they are, and an Enterprise Server may yet.
const STUDIO_TOKEN: &str = "7e1c90b5d3f2a846e0917bc4d85fa2361b6e9d07";
/// What the studio's Git is signed in to one remote with, by its URL alone.
const REMOTE_TOKEN: &str = "c4a81f6e2b97d035fa1468ce9b20d75e83fa4c16";
/// A token somebody else pasted into what they wrote, and a remark with it.
const PASTED: &str = "ghp_PqR7sT1uV5wX9yZ3aB8cD2eF6gH0iJ4kL7mN";
const REMARK: &str =
    "Steady\u{2066} it <b>here</b> too, as ghp_PqR7sT1uV5wX9yZ3aB8cD2eF6gH0iJ4kL7mN says.";

/// `secret` as it might be told or written down by somebody who did not mean
/// to: whole, its ends alone, spelled for a URL, or within something in
/// base64, wherever in that it falls.
fn forms(secret: &str) -> Vec<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD_NO_PAD};

    let mut forms = vec![
        secret.to_owned(),
        secret[..12].to_owned(),
        secret[secret.len() - 12..].to_owned(),
        secret.replace('_', "%5F"),
        secret.replace('_', "%5f"),
    ];
    // Whole groups of three alone are spelled alike whatever is around them.
    forms.extend((0..3).map(|at| {
        let whole = (secret.len() - at) / 3 * 3;
        STANDARD_NO_PAD.encode(&secret[at..at + whole])
    }));
    forms
}

/// Everything anybody was told, and everything logged, from a test's start.
struct Heard {
    told: Mutex<String>,
    logged: CapturedLog,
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
        let heard = Heard {
            told: Mutex::default(),
            logged: CapturedLog::begin(),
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
        let mut studio = HostedServer::start_with_git_configuration(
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

    /// Begins a Session on the studio in `directory` from the desk, with the
    /// `links` it is begun from beside the rest of what is asked.
    async fn begins(&self, directory: &Path, links: Value) -> SessionSnapshot {
        let mut asked = json!({
            "agent_selection": identity().selection,
            "execution_directory": { "path": directory },
            "prompt": { "id": PromptId::new(), "text": "Stop it", "skill_invocations": [] },
        });
        for (name, linked) in links.as_object().expect("what it links, by name") {
            asked[name] = linked.clone();
        }
        self.at_studio(Method::POST, "/v1/sessions", Some(asked))
            .await
    }

    /// The studio's Session `id` as the desk lists it now, where it is listed.
    async fn finds(&self, id: SessionId) -> Option<SessionSummary> {
        let listing: SessionListing = self.at_studio(Method::GET, "/v1/sessions", None).await;
        listing.0.into_iter().find_map(|item| match item {
            SessionListItem::Readable(listed) if listed.session.id == id => Some(*listed),
            _ => None,
        })
    }

    /// The studio's Session `id` as the desk lists it now.
    async fn listed(&self, id: SessionId) -> SessionSummary {
        self.finds(id).await.expect("the Session is listed")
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
                if let Some(listed) = self.finds(id).await.filter(&stands) {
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

    /// The studio's Provider started for a Session.
    async fn woken(&mut self) -> Woken {
        let start = timeout(PROGRESS_DEADLINE, self.studio.provider.next_start())
            .await
            .expect("the studio's Provider is started");
        let directory = start.execution_directory().to_owned();
        let broker = McpClient::handed(start.broker().expect("handed the Broker"));
        let (connected, turn) = at_work(start).await;
        for report in turn.reports() {
            self.heard.hear(&report.to_string());
        }
        Woken {
            directory,
            broker,
            connected,
            turn,
        }
    }

    /// Ends the Turn, and waits until the idle process is let go of.
    async fn finishes(&self, id: SessionId, woken: Woken) {
        let Woken {
            mut connected,
            turn,
            ..
        } = woken;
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
        let logged = self.heard.logged.heard();
        // What is told of the token saved, which is little enough to say.
        assert!(told.contains(&token_hint(STUDIO_TOKEN)));
        let mut kept = BTreeSet::new();
        for secret in [DESK_TOKEN, STUDIO_TOKEN, REMOTE_TOKEN] {
            for form in forms(secret) {
                for (what, said) in [("told somebody", &told), ("logged", &logged)] {
                    if let Some(at) = said.find(&form) {
                        let before = said[..at].char_indices().rev().nth(300);
                        let from = before.map_or(0, |(from, _)| from);
                        panic!("{form} was {what}, after: {}", &said[from..at]);
                    }
                }
                // The last is in the user's own Git configuration.
                if secret == REMOTE_TOKEN {
                    continue;
                }
                for root in [
                    self.desk.state_base(),
                    self.desk.config_root(),
                    self.studio.state_base(),
                    self.studio.config_root(),
                    self.widget.main.parent().unwrap(),
                ] {
                    kept.extend(files_holding(root, &form));
                }
            }
        }
        let kept = kept.into_iter().collect::<Vec<_>>();
        let [kept] = &kept[..] else {
            panic!("a token is kept but where it was saved: {kept:?}");
        };
        assert!(Path::new(kept).starts_with(self.studio.state_base()));
        assert!(kept.contains("ai.shaman.github-token"), "{kept}");
    }

    /// Git as whoever sits at the studio runs it.
    fn git(&self, directory: &Path, arguments: &[&str]) -> String {
        self.widget.git(directory, arguments)
    }

    async fn stop(self) {
        self.desk.shutdown().await;
        self.studio.shutdown().await;
    }
}

/// The studio's Provider as it was started for a Session.
struct Woken {
    /// Where it was started.
    directory: PathBuf,
    /// The Broker its Agent was handed.
    broker: McpClient,
    connected: ControlledProviderSession,
    /// The Turn it was started for.
    turn: TurnStart,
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
    github.on_graphql_request(|request| {
        is(request, "IssueDetail").then(|| {
            let number = request.variables["number"].as_u64().unwrap();
            detail_answer(issue_node("acme/widget", number, "OPEN", None), "WRITE")
        })
    });
    github.reject_planning_statuses();
    github
}

/// Whether `event` is a line a hook wrote.
fn hook_wrote(event: &GitActionEventKind) -> bool {
    matches!(event, GitActionEventKind::HookOutput { .. })
}

/// Each line `events` hold of what hooks wrote: by which hook, on which
/// stream, and what.
fn hooks_heard(events: &[GitActionEvent]) -> Vec<(&str, GitHookStream, &str)> {
    let mut running = "none";
    let mut heard = Vec::new();
    for event in events {
        match &event.event {
            GitActionEventKind::HookStarted { hook } => running = hook,
            GitActionEventKind::HookOutput { stream, text } => {
                heard.push((running, *stream, text.as_str()));
            }
            _ => {}
        }
    }
    heard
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
    paired.begins(&main, json!({})).await;
    let _at_widget = paired.woken().await;
    let at_gears = paired.begins(&gears, json!({})).await;
    let _at_gears = paired.woken().await;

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
                "hide_workspaces": [{ "origin": REMOTE, "workspace_id": at_gears.session.workspace.id }],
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

    // The desk's Client is told whom the studio's GitHub takes it for and
    // nothing of how, and may change none of it. Its Sidekick is told neither:
    // no Tool of the Broker's reads how a Forge Host stands, on purpose.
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

    // A remote that refuses the studio's Git says back what it was signed in
    // with, and the desk is told all it said but that.
    let remote = FakeGithub::start(Flavor::DotCom).await;
    let signed_in = STANDARD.encode(format!("x-access-token:{REMOTE_TOKEN}"));
    remote.on_path(
        Method::GET,
        "/acme/gears.git/info/refs",
        FakeResponse::bytes(
            "text/plain",
            format!("No entry for {REMOTE_TOKEN}\nnor for Basic {signed_in}\n"),
        )
        .with_status(403),
    );
    let reached = remote.origin().replace("http://", "");
    paired.widget.configure(
        &format!("url.http://x-access-token:{REMOTE_TOKEN}@{reached}/acme/gears.git.insteadOf"),
        "https://github.com/acme/gears.git",
    );
    paired.widget.configure("http.proxy", "");
    let (status, refused) = paired
        .asks(
            &studio(),
            Method::POST,
            GIT_CHECKOUT_PR_PATH,
            Some(json!({ "directory": gears, "reference": "7", "mode": "worktree" })),
        )
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused}");
    let refused: SessionError = decoded(&refused);
    assert!(
        refused
            .message
            .contains("remote: No entry for *** remote: nor for Basic ***"),
        "{refused:?}"
    );
    assert!(!remote.requests().is_empty());

    // Why GitHub refuses the studio is told in GitHub's own words, but for the
    // token in them, however it is spelled: of a read, of a write, and of a
    // pull request.
    let encoded = STANDARD.encode(format!("x-access-token:{STUDIO_TOKEN}"));
    let (start, end) = STUDIO_TOKEN.split_at(19);
    let said = format!(
        "Not with {STUDIO_TOKEN} or x-access-token%3A{STUDIO_TOKEN}, Basic {encoded} or {start}\n \
         {end}, says your organisation"
    );
    let told = "Not with [credential withheld] or x-access-token%3A[credential withheld], Basic \
                [credential withheld] or [credential withheld], says your organisation";
    let refusing = said.clone();
    paired.hub.fake.on_graphql_request(move |request| {
        let refused = is(request, "IssueDetail") || request.query.contains("pullRequest(number:");
        refused.then(|| {
            FakeResponse::json(json!({
                "data": null, "errors": [{ "type": "FORBIDDEN", "message": refusing }],
            }))
        })
    });
    paired.hub.fake.only_on(
        Method::POST,
        "/repos/acme/widget/issues/12/comments",
        FakeResponse::status(422).with_json(json!({
            "message": "Validation Failed", "errors": [{ "message": said }],
        })),
    );
    let twelve = issue("acme/widget", 12);
    for (path, asked, code) in [
        (
            ISSUE_DETAIL_PATH,
            json!({ "issue": twelve }),
            SessionErrorCode::IssueRefused,
        ),
        (
            ISSUE_COMMENTS_PATH,
            json!({ "issue": twelve, "body": "Hello" }),
            SessionErrorCode::IssueRefused,
        ),
        (
            GIT_RESOLVE_PR_PATH,
            json!({ "directory": main, "reference": "7" }),
            SessionErrorCode::ForgeUnavailable,
        ),
    ] {
        let (_, refused) = paired
            .asks(&studio(), Method::POST, path, Some(asked))
            .await;
        let refused: SessionError = decoded(&refused);
        assert_eq!(refused.code, code, "{path}: {refused:?}");
        match path {
            ISSUE_DETAIL_PATH => {
                assert_eq!(refused.issue.as_deref(), Some(&IssueErrorKind::Forbidden));
            }
            ISSUE_COMMENTS_PATH => assert_eq!(
                refused.issue.as_deref(),
                Some(&IssueErrorKind::InvalidInput)
            ),
            _ => assert_eq!(refused.forge.as_deref(), Some(&ForgeErrorKind::Forbidden)),
        }
        assert_eq!(refused.message, told, "{path}");
    }

    // The studio's rate limit spent, the desk goes on reading with its own.
    paired
        .hub
        .fake
        .on_graphql_request(|_| Some(FakeResponse::too_many_requests(3600)));
    let spent = paired.hub.fake.requests().len();
    let desk_asked = paired.desk_github.requests().len();
    let unread = json!({ "issue": issue("acme/widget", 40) });
    let (status, refused) = paired
        .asks(
            &studio(),
            Method::POST,
            ISSUE_DETAIL_PATH,
            Some(unread.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refused}");
    let refused: SessionError = decoded(&refused);
    assert!(
        matches!(
            refused.issue.as_deref(),
            Some(IssueErrorKind::RateLimited { .. })
        ),
        "{refused:?}"
    );
    let (status, read) = paired
        .asks(
            &Outlook::Local,
            Method::POST,
            ISSUE_DETAIL_PATH,
            Some(unread),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let read: IssueDetail = decoded(&read);
    assert_eq!(read.summary.title, "Issue 40");
    for (origin, limited) in [(studio(), true), (Outlook::Local, false)] {
        let (status, standing) = paired
            .asks(&origin, Method::GET, FORGE_STATUS_PATH, None)
            .await;
        assert_eq!(status, StatusCode::OK, "{standing}");
        let standing: ForgeStatus = decoded(&standing);
        assert_eq!(standing.hosts[0].rate_limited_until.is_some(), limited);
    }
    assert!(paired.hub.fake.requests().len() > spent);
    assert!(paired.desk_github.requests().len() > desk_asked);

    paired.keeps_its_secrets().await;
    paired.stop().await;
}

/// One piece of work from the issue it begins at to its pull request's merge,
/// all of it the studio's and all of it led from the desk.
#[tokio::test]
async fn work_on_a_remote_is_led_from_an_issue_to_its_merge() {
    let mut paired = Paired::start().await;
    paired.hub.stands(|world| {
        // Its first 8 KiB end within a token somebody pasted.
        world.issue_body = format!("\u{202e}{}{PASTED} and on", "wobble ".repeat(1169));
    });
    let main = paired.widget.main.clone();

    // The Agent is told what the issue says, 8 KiB of it, ahead of the user's
    // words, which stand in the Transcript as they were typed.
    let begun = paired
        .begins(
            &main,
            json!({ "linked_issues": [{ "issue": issue("acme/widget", 12) }] }),
        )
        .await;
    let id = begun.session.id;
    assert_eq!(begun.linked_issues[0].title, "It wobbles");
    let mut woken = paired.woken().await;
    assert_eq!(woken.turn.prompt(), "Stop it");
    let [Report::IssueContext(context)] = woken.turn.reports() else {
        panic!("it is told of its issue: {:?}", woken.turn.reports());
    };
    let carried = context.to_string().matches("wobble ").count() * "wobble ".len();
    assert!((8180..=8192).contains(&carried), "{carried}");
    let context = context.to_string();
    assert!(context.contains("cut short"), "{context}");
    assert!(!context.contains("ghp_") && !context.contains('\u{202e}'));
    let transcript = paired.snapshot(id).await;
    assert_eq!(transcript.prompts.len(), 1);
    assert_eq!(transcript.prompts[0].text, "Stop it");
    assert!(!json!(transcript).to_string().contains("wobble wobble"));
    let agents_tools = woken.broker.listed_forge_tools().await;
    std::fs::write(main.join("steady.txt"), "steady\n").unwrap();
    paired.finishes(id, woken).await;

    // What it changed is committed, pushed and opened in one action, its hooks
    // heard at the desk as they run, and a token one prints withheld.
    paired.hub.stands(|world| {
        world.checks = vec![("test", None, 101, 1)];
    });
    // On stderr, since some Gits send all a hook writes there.
    paired
        .hooks
        .steps("pre-commit", &["err looking it over", "wait looked"]);
    paired.hooks.steps(
        "pre-push",
        &[
            &format!("err pushing as {STUDIO_TOKEN}"),
            "wait pushed",
            "out all well",
        ],
    );
    let before = paired.git(&main, &["rev-parse", "HEAD"]);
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
    let committing = following.until(hook_wrote).await;
    paired.heard.hear(&json!(committing).to_string());
    assert_eq!(
        hooks_heard(&committing),
        [("pre-commit", GitHookStream::Stderr, "looking it over")]
    );
    assert_eq!(paired.git(&main, &["rev-parse", "HEAD"]), before);
    paired.hooks.touch("looked");
    let pushing = following.until(hook_wrote).await;
    paired.heard.hear(&json!(pushing).to_string());
    assert_eq!(
        hooks_heard(&pushing),
        [("pre-push", GitHookStream::Stderr, "pushing as ***")]
    );
    assert_ne!(paired.git(&main, &["rev-parse", "HEAD"]), before);
    assert_eq!(paired.widget.pushed(), ["main"], "the hook has yet to end");
    paired.hooks.touch("pushed");
    let ran: Ran = following.through().await;
    paired.heard.hear(&json!(ran.events).to_string());
    // What Git says itself once the hook has ended may yet be told for its.
    assert_eq!(ran.output()[0], "all well");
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
    let woken = paired.woken().await;
    assert!(!woken.turn.has_prompt());
    let [Report::PullRequestWatch(failed)] = woken.turn.reports() else {
        panic!("it is told what came of it: {:?}", woken.turn.reports());
    };
    assert!(
        failed.to_string().contains("- Checks failed on "),
        "{failed}"
    );
    paired.finishes(id, woken).await;
    let quiet = paired
        .listed_where(id, "it waits on nothing", |listed| {
            listed.session.monitoring_since.is_none()
        })
        .await;
    let watched = quiet.linked_pull_requests[0].watch;
    assert!(watched.is_some_and(|watch| !watch.holding), "{watched:?}");
    let said_at = moment(paired.clock.now().0 / 1000 + 1);
    paired.hub.stands(|world| {
        world.remarks.push(("octo", REMARK, said_at));
    });
    paired.hand.advance(SWEEP);
    let woken = paired.woken().await;
    let [Report::PullRequestWatch(remarked)] = woken.turn.reports() else {
        panic!("it is told of the remark: {:?}", woken.turn.reports());
    };
    assert!(
        remarked
            .to_string()
            .contains("\"Steady it here too, as [credential withheld] says.\""),
        "{remarked}"
    );
    paired.finishes(id, woken).await;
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
        .any(|said| said == "Steady it <b>here</b> too, as [credential withheld] says.");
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
    // Each is a Tool the studio's own Agent was offered, and none a Sidekick
    // knows of.
    let sidekicks_tools = sidekick.listed_forge_tools().await;
    for tool in WRITES.iter().chain(&MERGE).chain(&WATCHES) {
        let offered = |tools: &[String]| tools.iter().any(|offered| offered == tool);
        assert!(offered(&agents_tools), "{tool}: {agents_tools:?}");
        assert!(!offered(&sidekicks_tools), "{tool}");
        let mut arguments = well_formed(tool, "acme/widget");
        arguments["origin"] = json!(REMOTE);
        let refused = sidekick.call_tool_raw(tool, arguments).await;
        paired.heard.hear(&refused.to_string());
        assert_eq!(
            refused["error"]["message"],
            format!("The Broker offers no Tool named `{tool}`"),
            "{refused}"
        );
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
    paired.git(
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
    assert_eq!(links(&paired.listed(id).await), expected);
    paired.studio = paired.studio.restart().await;
    paired.studio.runtime().declare_process_per_session();
    assert_eq!(links(&paired.listed(id).await), expected);

    // Merged, its Agent is started where it works now to be told so, and the
    // Watch is over.
    paired.hub.stands(|world| world.state = "MERGED");
    paired.hand.advance(SWEEP);
    let woken = paired.woken().await;
    assert_eq!(woken.directory, aside);
    let told = woken.turn.reports().iter().map(ToString::to_string);
    let told = told.collect::<Vec<_>>().join("\n");
    assert!(told.contains("so Shaman stopped watching it"), "{told}");
    paired.finishes(id, woken).await;
    let done = paired
        .listed_where(id, "it is watched no longer", |listed| {
            listed.linked_pull_requests[0].watch.is_none()
        })
        .await;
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

/// A fork's pull request, found and checked out on the studio from the desk,
/// and worked on in a Session there: its Agent is told what it is about, what
/// is pushed reaches the fork, and the Session stays linked to it.
#[tokio::test]
async fn a_forks_pull_request_is_checked_out_on_a_remote_and_worked_on_there() {
    let mut paired = Paired::start().await;
    let main = paired.widget.main.clone();
    // The fork is GitHub's alone: no remote of the clone names it.
    let fork = paired.widget.origin.with_file_name("fork.git");
    paired.git(&main, &["init", "--quiet", "--bare", &spelled(&fork)]);
    paired.widget.configure(
        &format!("url.{}.insteadOf", spelled(&fork)),
        "https://github.com/forker/widget.git",
    );
    let head = paired.git(&main, &["rev-parse", "fix"]);
    for (repository, reference) in [
        (&fork, "refs/heads/patch-1"),
        (&paired.widget.origin, "refs/pull/7/head"),
    ] {
        let pushed = format!("fix:{reference}");
        paired.git(&main, &["push", "--quiet", &spelled(repository), &pushed]);
    }
    paired.git(&main, &["switch", "--quiet", "main"]);
    paired.git(&main, &["branch", "--quiet", "-D", "fix"]);
    paired.hub.stands(|world| {
        world.head.clone_from(&head);
        world.fork = Some(("forker/widget", "patch-1"));
    });

    let found: ResolvedPullRequest = paired
        .at_studio(
            Method::POST,
            GIT_RESOLVE_PR_PATH,
            Some(json!({ "directory": main, "reference": "#7" })),
        )
        .await;
    assert_eq!(found.pull_request.repository, "acme/widget");
    assert_eq!(found.head_repository.as_deref(), Some("forker/widget"));
    assert!(found.is_cross_repository && found.maintainer_can_modify);
    let checked: PullRequestCheckout = paired
        .at_studio(
            Method::POST,
            GIT_CHECKOUT_PR_PATH,
            Some(json!({ "directory": main, "reference": "#7", "mode": "worktree" })),
        )
        .await;
    let worktree = checked.execution_directory.path.clone();
    assert_eq!(checked.branch, "patch-1");
    assert!(checked.is_on_pr_head && checked.pushable && !checked.reused_worktree);
    assert_ne!(worktree, main);
    assert_eq!(paired.git(&worktree, &["rev-parse", "HEAD"]), head);

    // Begun there linked to it, its first Turn is told what it is about ahead
    // of the user's words, which stand alone in the Transcript.
    let links = json!({ "linked_pull_requests": [checked.link] });
    let begun = paired.begins(&worktree, links).await;
    let id = begun.session.id;
    let woken = paired.woken().await;
    assert_eq!(woken.directory, worktree);
    assert_eq!(woken.turn.prompt(), "Stop it");
    let [Report::PullRequest(context)] = woken.turn.reports() else {
        panic!("it is told of its pull request: {:?}", woken.turn.reports());
    };
    assert_eq!(
        (context.number, context.repository.as_str()),
        (7, "acme/widget")
    );
    let context = context.to_string();
    assert!(context.contains("<pull-request-text-"), "{context}");
    assert!(context.contains("Title: Fix it"), "{context}");
    assert!(context.contains("Branches: main ← patch-1"), "{context}");
    assert!(context.contains("\nWhy not\n"), "{context}");
    let transcript = paired.snapshot(id).await;
    assert_eq!(transcript.prompts[0].text, "Stop it");
    assert!(
        !json!(transcript.activities)
            .to_string()
            .contains("Title: Fix it")
    );
    std::fs::write(worktree.join("steady.txt"), "steady\n").unwrap();
    paired.finishes(id, woken).await;

    // What is committed there is pushed to the fork's own branch.
    let action: StackedGitActionStarted = paired
        .at_studio(
            Method::POST,
            GIT_STACKED_ACTIONS_PATH,
            Some(json!({
                "directory": worktree, "action": "commit_push", "session_id": id,
                "commit_message": "Steady the widget",
            })),
        )
        .await;
    let ran = paired.follows(&action).await.through().await;
    paired.heard.hear(&json!(ran.events).to_string());
    ran.finished();
    let steadied = paired.git(&worktree, &["rev-parse", "HEAD"]);
    assert_ne!(steadied, head);
    assert_eq!(
        paired.git(&fork, &["rev-parse", "refs/heads/patch-1"]),
        steadied
    );
    assert_eq!(paired.widget.pushed(), ["main"]);

    paired.studio = paired.studio.restart().await;
    paired.studio.runtime().declare_process_per_session();
    let listed = paired.listed(id).await;
    let [link] = &listed.linked_pull_requests[..] else {
        panic!("it links its pull request: {listed:?}");
    };
    assert_eq!(
        (link.pull_request.number, link.source),
        (7, PullRequestLinkSource::Checkout)
    );
    assert_eq!(listed.session.execution_directory.path, worktree);

    paired.keeps_its_secrets().await;
    paired.stop().await;
}
