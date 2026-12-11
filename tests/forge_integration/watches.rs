//! Watches of pull requests (ADR-0111), as a whole Server runs them against
//! the fake GitHub: holding their Sessions Monitoring through restarts with
//! no history read, polled in batches that spend little, and waking an idle
//! Agent whose Provider process was let go — in a Worktree since Reclaimed,
//! too — to be told what became of each, with a Watch Outcome for whoever
//! reads the Transcript.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use eventsource_stream::Eventsource;
use futures_util::StreamExt as _;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        Activity, AgentId, AgentIdentity, AgentSelection, GIT_ACTION_EVENT,
        GIT_STACKED_ACTIONS_PATH, GitActionEvent, GitActionEventKind, ModelId, PromptId,
        ProviderId, PullRequestCheckState, PullRequestRef, PullRequestState, PullRequestStatuses,
        PullRequestWatchSummary, PullRequestWatchUntil, SessionError, SessionErrorCode, SessionId,
        SessionListItem, SessionListing, SessionPullRequestLink, SessionPullRequestLinks,
        SessionSnapshot, SessionSummary, SettingMutation, StackedGitActionStarted, TurnStatus,
        UnwatchPullRequestRequest, WatchKind, WatchOutcomeStatus, WatchPullRequestAnswer,
        WatchPullRequestRequest, git_stacked_action_events_path,
    },
    provider::{
        ProviderCommandStatus, ProviderEvent, ProviderResumeState, ProviderSubagentId,
        ProviderWatchId, ProviderWatchOutcome,
    },
    server::{ManualClock, RunningServer, ServerClock, ServerConfig, ServerTimings},
    source_control::GitSourceControl,
};
use tokio::time::timeout;

use super::fixture::access_to;
use crate::support::{
    PROGRESS_DEADLINE, begin_sidekick,
    enabled_server::spawn_with_source_control,
    fake_github::{FakeGithub, FakeResponse, Flavor},
    loopback_client, mark_managed, named_events,
    provider::{ControlledProvider, ControlledProviderSession, TurnStart},
};

/// The Provider every Session here runs on: one a Setting turns off.
const PROVIDER: &str = "claude";
/// How long apart a Server looks at the pull requests it watches.
pub(super) const SWEEP: Duration = Duration::from_secs(2 * 60);
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// What a pull request stands at on the fake GitHub, moved by a test.
#[derive(Clone)]
struct Standing {
    state: &'static str,
    head: String,
    branch: &'static str,
    /// Each check's name, status and conclusion.
    checks: Vec<(&'static str, &'static str, Option<&'static str>)>,
    /// Each comment's author, what it says, and when, in RFC 3339.
    comments: Vec<(&'static str, &'static str, String)>,
    mergeable: &'static str,
    /// When a review's thread, longer than one page, was last replied to: the
    /// reply is on its last page.
    long_thread: Option<String>,
}

impl Default for Standing {
    fn default() -> Self {
        Self {
            state: "OPEN",
            head: HEAD.to_owned(),
            branch: "fix",
            checks: vec![("test", "IN_PROGRESS", None)],
            comments: Vec::new(),
            mergeable: "MERGEABLE",
            long_thread: None,
        }
    }
}

impl Standing {
    /// Everything any read of it asks for.
    fn answer(&self, number: u64) -> Value {
        let mut counts = std::collections::BTreeMap::<&str, u64>::new();
        for (_, status, conclusion) in &self.checks {
            *counts.entry(conclusion.unwrap_or(status)).or_default() += 1;
        }
        let rollup = if self.checks.is_empty() {
            Value::Null
        } else {
            let state = if self.checks.iter().any(|check| check.2 == Some("FAILURE")) {
                "FAILURE"
            } else if self.checks.iter().any(|check| check.2.is_none()) {
                "PENDING"
            } else {
                "SUCCESS"
            };
            json!({ "state": state, "contexts": {
                "checkRunCountsByState": counts.iter()
                    .map(|(state, count)| json!({ "state": state, "count": count }))
                    .collect::<Vec<_>>(),
                "statusContextCountsByState": [],
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": self.checks.iter().map(|(name, status, conclusion)| json!({
                    "__typename": "CheckRun", "name": name, "status": status,
                    "conclusion": conclusion, "isRequired": false,
                    "detailsUrl": format!("https://ci.example/{name}"),
                })).collect::<Vec<_>>(),
            } })
        };
        let commits = json!({ "nodes": [{ "commit": { "statusCheckRollup": rollup } }] });
        json!({ "pullRequest": {
            "number": number, "title": "Fix it", "body": "", "state": self.state,
            "url": format!("https://github.com/acme/widget/pull/{number}"),
            "isDraft": false, "headRefName": self.branch, "baseRefName": "main",
            "headRefOid": self.head, "updatedAt": "2026-12-01T00:00:00Z",
            "mergeable": self.mergeable, "mergeStateStatus": "BLOCKED", "reviewDecision": null,
            "author": { "login": "me" }, "headRepository": { "nameWithOwner": "acme/widget" },
            "headRepositoryOwner": { "login": "acme" },
            "mergeCommit": (self.state == "MERGED")
                .then(|| json!({ "oid": "3b2f958603a51d8c42c4ede02eee7b8cb310b2d9" })),
            "mergeQueueRemovals": { "filteredCount": 0, "nodes": [] },
            "commits": commits, "head": commits,
            "comments": {
                "totalCount": self.comments.len(),
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": self.comments.iter().enumerate().map(|(at, (login, body, when))| json!({
                    "id": format!("comment-{at}"), "body": body, "createdAt": when,
                    "updatedAt": when, "lastEditedAt": null, "isMinimized": false,
                    "url": format!("https://github.com/acme/widget/pull/{number}#{at}"),
                    "author": { "login": login },
                })).collect::<Vec<_>>(),
            },
            "reviews": { "totalCount": 0, "nodes": [],
                         "pageInfo": { "hasNextPage": false, "endCursor": null } },
            "reviewThreads": { "totalCount": usize::from(self.long_thread.is_some()),
                               "nodes": self.long_thread.iter().map(|_| json!({
                                   "id": "thread-1", "path": "src/lib.rs", "comments": {
                                       "pageInfo": { "hasNextPage": true, "endCursor": "51" },
                                       "nodes": [],
                                   }
                               })).collect::<Vec<_>>(),
                               "pageInfo": { "hasNextPage": false, "endCursor": null } },
        } })
    }
}

/// A fake GitHub on which every pull request of `acme/widget` stands as a
/// test says.
pub struct Widget {
    pub fake: FakeGithub,
    standing: Arc<Mutex<Standing>>,
}

impl Widget {
    pub async fn start() -> Self {
        let fake = FakeGithub::start(Flavor::DotCom).await;
        let standing = Arc::new(Mutex::new(Standing::default()));
        let answering = Arc::clone(&standing);
        fake.on_graphql_field("repository", move |field, variables| {
            // One asked for by its branch is looked for, and none is found.
            let Some(number) = variables[format!("{}_number", field.key())].as_u64() else {
                return json!({ "pullRequests": { "nodes": [] } });
            };
            answering.lock().unwrap().answer(number)
        });
        let answering = Arc::clone(&standing);
        fake.on_graphql_field("node", move |field, variables| {
            let alias = field.key();
            assert_eq!(variables[format!("{alias}_thread")], "thread-1");
            assert_eq!(variables[format!("{alias}_after")], "51");
            let when = answering.lock().unwrap().long_thread.clone();
            json!({ "comments": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{
                    "id": "reply", "body": "Still wrong here.", "createdAt": when,
                    "updatedAt": when, "lastEditedAt": null, "isMinimized": false,
                    "url": "https://github.com/acme/widget/pull/7#reply",
                    "author": { "login": "octo" },
                }],
            } })
        });
        fake.on(
            Method::GET,
            "/user",
            FakeResponse::json(json!({ "login": "me" })),
        );
        fake.on(
            Method::GET,
            "/repos/acme/widget/actions/runs",
            FakeResponse::json(json!({ "workflow_runs": [] })).with_etag("\"runs\""),
        );
        Self { fake, standing }
    }

    fn stands(&self, change: impl FnOnce(&mut Standing)) {
        change(&mut self.standing.lock().unwrap());
    }

    fn checks(&self, conclusion: Option<&'static str>) {
        let status = if conclusion.is_some() {
            "COMPLETED"
        } else {
            "IN_PROGRESS"
        };
        self.stands(|standing| standing.checks = vec![("test", status, conclusion)]);
    }

    /// The GraphQL requests asking for fingerprints, and those for anything
    /// more of a watched pull request.
    fn reads(&self) -> (usize, usize) {
        let requests = self.fake.graphql_requests();
        let fingerprints = requests
            .iter()
            .filter(|request| request.query.contains("checkRunCountsByState"))
            .count();
        let whole = requests
            .iter()
            .filter(|request| request.query.contains("mergeCommit"))
            .count();
        (fingerprints, whole)
    }
}

fn identity() -> AgentIdentity {
    AgentIdentity {
        agent: AgentId::new("watcher"),
        selection: AgentSelection {
            provider: ProviderId::new(PROVIDER),
            model: ModelId::new("test"),
            options: vec![],
        },
    }
}

fn resume() -> ProviderResumeState {
    ProviderResumeState::new(json!({ "conversation": "kept" }))
}

/// A Server watching the fake GitHub on a clock the test moves, with the
/// directories it is started over again.
struct Watching {
    widget: Widget,
    server: Option<RunningServer>,
    provider: ControlledProvider,
    hand: ManualClock,
    clock: ServerClock,
    state: tempfile::TempDir,
    config: tempfile::TempDir,
    directory: tempfile::TempDir,
    timings: fn(ServerTimings) -> ServerTimings,
}

impl Watching {
    async fn start(timings: fn(ServerTimings) -> ServerTimings) -> Self {
        Self::with_settings(timings, "{}").await
    }

    async fn with_settings(timings: fn(ServerTimings) -> ServerTimings, settings: &str) -> Self {
        let (clock, hand) = ServerClock::manual();
        let config = tempfile::tempdir().unwrap();
        std::fs::write(config.path().join("shaman.jsonc"), settings).unwrap();
        let mut watching = Self {
            widget: Widget::start().await,
            server: None,
            provider: ControlledProvider::new().1,
            hand,
            clock,
            state: tempfile::tempdir().unwrap(),
            config,
            directory: tempfile::tempdir().unwrap(),
            timings,
        };
        watching.serve().await;
        watching
    }

    /// Starts a Server over what is stored, its Provider launching a process
    /// for each Session, let go of once idle for a moment.
    async fn serve(&mut self) {
        let config = ServerConfig::new(self.state.path(), "pr-watches".to_owned())
            .unwrap()
            .with_config_dir(self.config.path());
        let timings = (self.timings)(
            ServerTimings {
                shutdown_grace: Duration::from_millis(5),
                clock: self.clock.clone(),
                ..ServerTimings::default()
            }
            .with_provider_idle_shutdown(Duration::from_millis(50)),
        )
        .with_forge(access_to(
            &self.widget.fake,
            &[("GH_TOKEN", "ghp_watches0123456789")],
        ));
        let (runtime, provider) =
            ControlledProvider::with_provider(ProviderId::new(PROVIDER), Vec::new());
        runtime.declare_process_per_session();
        let server = spawn_with_source_control(
            config,
            vec![runtime],
            timings,
            Arc::new(GitSourceControl::default()),
        )
        .await
        .expect("spawn the Server");
        self.server = Some(server);
        self.provider = provider;
    }

    async fn restart(&mut self) {
        self.stop().await;
        self.serve().await;
    }

    async fn stop(&mut self) {
        let server = self.server.take().expect("a Server runs");
        server.shutdown().await.unwrap();
    }

    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> reqwest::Response {
        let descriptor = self.server.as_ref().expect("a Server runs").descriptor();
        let request = loopback_client()
            .request(method, format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token);
        match body {
            Some(body) => request.json(&body),
            None => request,
        }
        .send()
        .await
        .expect("ask the Server")
    }

    async fn answer<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> T {
        let response = self.ask(method, path, body).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}: {text}"))
    }

    async fn begin(&self, directory: &Path) -> SessionId {
        let snapshot: SessionSnapshot = self
            .answer(
                Method::POST,
                "/v1/sessions",
                Some(json!({
                    "agent_selection": identity().selection,
                    "execution_directory": { "path": directory },
                    "prompt": { "id": PromptId::new(), "text": "Open a pull request",
                                "skill_invocations": [] },
                })),
            )
            .await;
        snapshot.session.id
    }

    /// A Session whose first Turn is done, and its Provider connection.
    async fn idle(&mut self) -> (SessionId, ControlledProviderSession) {
        let directory = self.directory.path().to_owned();
        let session_id = self.begin(&directory).await;
        let (connected, turn) = self.woken().await;
        self.finish(session_id, &connected, turn).await;
        (session_id, connected)
    }

    /// The Provider started for a Session, and the Turn it is started for.
    async fn woken(&mut self) -> (ControlledProviderSession, TurnStart) {
        let start = timeout(PROGRESS_DEADLINE, self.provider.next_start())
            .await
            .expect("the Provider is started");
        let mut connected = start.succeed_with_resume(identity(), Some(resume()));
        let turn = timeout(PROGRESS_DEADLINE, connected.next_turn())
            .await
            .expect("a Turn begins");
        (connected, turn)
    }

    async fn finish(
        &self,
        session_id: SessionId,
        connected: &ControlledProviderSession,
        turn: TurnStart,
    ) {
        turn.succeed();
        self.settles(session_id, connected).await;
    }

    /// Ends the Turn the Provider has taken.
    async fn settles(&self, session_id: SessionId, connected: &ControlledProviderSession) {
        connected.emit(ProviderEvent::TurnCompleted);
        self.session_where(session_id, "the Turn settles", |snapshot| {
            snapshot.turns.iter().all(|turn| turn.status.is_terminal())
                && snapshot.session.working_since.is_none()
        })
        .await;
    }

    async fn session_where(
        &self,
        session_id: SessionId,
        what: &str,
        stands: impl Fn(&SessionSnapshot) -> bool,
    ) -> SessionSnapshot {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                let snapshot: SessionSnapshot = self
                    .answer(Method::GET, &format!("/v1/sessions/{session_id}"), None)
                    .await;
                if stands(&snapshot) {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never: {what}"))
    }

    /// The Session as it is listed, which reads no history of it.
    async fn listed(&self, session_id: SessionId) -> SessionSummary {
        let listing: SessionListing = self.answer(Method::GET, "/v1/sessions", None).await;
        listing
            .0
            .into_iter()
            .find_map(|item| match item {
                SessionListItem::Readable(summary) if summary.session.id == session_id => {
                    Some(*summary)
                }
                _ => None,
            })
            .expect("the Session is listed")
    }

    async fn listed_where(
        &self,
        session_id: SessionId,
        what: &str,
        stands: impl Fn(&SessionSummary) -> bool,
    ) -> SessionSummary {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                let summary = self.listed(session_id).await;
                if stands(&summary) {
                    return summary;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never: {what}"))
    }

    async fn watch(&self, session_id: SessionId, number: u64) -> WatchPullRequestAnswer {
        self.watch_until(session_id, number, None).await
    }

    async fn watch_until(
        &self,
        session_id: SessionId,
        number: u64,
        until: Option<&str>,
    ) -> WatchPullRequestAnswer {
        let mut body = json!({ "pull_request": pull_request(number) });
        if let Some(until) = until {
            body["until"] = until.into();
        }
        self.answer(
            Method::PUT,
            &format!("/v1/sessions/{session_id}/pull-requests/watch"),
            Some(body),
        )
        .await
    }

    /// Watches the pull request, checks still running, until the Watch has
    /// read it and the Provider's idle process is let go.
    async fn watch_and_let_go(
        &self,
        session_id: SessionId,
        connected: &mut ControlledProviderSession,
    ) -> PullRequestWatchSummary {
        self.watch(session_id, 7).await;
        let summary = self
            .listed_where(session_id, "the Watch reads its baseline", |summary| {
                watched(&summary.linked_pull_requests)
                    .is_some_and(|watch| watch.last_checked_at.is_some())
            })
            .await;
        timeout(PROGRESS_DEADLINE, connected.next_shutdown())
            .await
            .expect("the idle Provider process is let go while the Watch holds");
        watched(&summary.linked_pull_requests).unwrap()
    }

    async fn interrupt(&self, session_id: SessionId) -> StatusCode {
        self.ask(
            Method::POST,
            &format!("/v1/sessions/{session_id}/interrupt"),
            None,
        )
        .await
        .status()
    }

    /// Pushes the branch checked out in `directory` to `fix` by a stacked git
    /// action, answering whether that moved it there.
    async fn push(&self, directory: &Path) -> bool {
        let begun: StackedGitActionStarted = self
            .answer(
                Method::POST,
                GIT_STACKED_ACTIONS_PATH,
                Some(json!({ "directory": directory, "action": "push" })),
            )
            .await;
        // Told to its end, which is when the events end.
        let path = git_stacked_action_events_path(begun.action_id);
        let told = self.ask(Method::GET, &path, None).await;
        let events = Eventsource::eventsource(told.bytes_stream());
        let mut events = named_events::<_, GitActionEvent>(
            Box::pin(events.map(|event| event.expect("read the event stream"))),
            GIT_ACTION_EVENT,
        );
        while let Some(event) = timeout(PROGRESS_DEADLINE, events.next()).await.unwrap() {
            match event.event {
                GitActionEventKind::ActionFinished { outcome } => {
                    let push = outcome.push.expect("it pushed");
                    assert_eq!(push.branch, "fix");
                    return !push.up_to_date;
                }
                GitActionEventKind::ActionFailed { outcome } => panic!("{outcome:?}"),
                _ => {}
            }
        }
        panic!("the push never finished");
    }

    /// Moves time on to the next sweep and waits for it to have asked.
    async fn sweep(&self) {
        let (before, _) = self.widget.reads();
        self.hand.advance(SWEEP);
        self.until("a sweep asks", || self.widget.reads().0 > before)
            .await;
    }

    async fn until(&self, what: &str, stands: impl Fn() -> bool) {
        timeout(PROGRESS_DEADLINE, async {
            while !stands() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never: {what}"));
    }

    /// The moment `seconds` past now on the Server's clock, as GitHub writes
    /// one.
    fn moment(&self, seconds: u64) -> String {
        moment(self.clock.now().0 / 1_000 + seconds)
    }
}

/// The moment `at`, in seconds since the Unix epoch, as GitHub writes one.
pub(super) fn moment(at: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(i64::try_from(at).unwrap())
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}

pub fn pull_request(number: u64) -> Value {
    json!({ "forge": "github", "host": "github.com", "repository": "acme/widget",
            "number": number })
}

/// A Prompt of `text`, as a person sends one.
fn admitted(text: &str) -> Value {
    json!({ "prompt": { "id": PromptId::new(), "text": text, "skill_invocations": [] },
            "delivery": "steer" })
}

/// The Watch of the first pull request linked, where one follows it.
fn watched(links: &[SessionPullRequestLink]) -> Option<PullRequestWatchSummary> {
    links.first()?.watch
}

/// What `turn` was told, where a Report is the whole of its input.
fn told(turn: &TurnStart) -> String {
    assert!(!turn.has_prompt(), "no Prompt stands in for the user's");
    turn.reports()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// How each Turn of the Session begins that a Watch Outcome heads.
fn outcomes(snapshot: &SessionSnapshot) -> Vec<(WatchOutcomeStatus, String)> {
    snapshot
        .activities
        .iter()
        .filter_map(|activity| match activity {
            Activity::WatchOutcome {
                status, summary, ..
            } => Some((*status, summary.clone().unwrap_or_default())),
            _ => None,
        })
        .collect()
}

/// A Subagent's work is its parent's to watch for, and a Sidekick's own
/// Session works on no one thing.
#[tokio::test]
async fn neither_a_subagent_nor_a_sidekick_watches_a_pull_request() {
    let mut watching = Watching::start(|timings| timings).await;
    let directory = watching.directory.path().to_owned();
    let session_id = watching.begin(&directory).await;
    let (connected, turn) = watching.woken().await;
    turn.succeed();
    connected
        .emit_and_wait_until_observed(ProviderEvent::SubagentStarted {
            subagent_id: ProviderSubagentId::new("task-1"),
            name: "Explore".to_owned(),
            description: "Map the seams".to_owned(),
            delegation: None,
        })
        .await;
    let parent = watching
        .session_where(session_id, "the Subagent's row stands", |snapshot| {
            !snapshot.activities.is_empty()
        })
        .await;
    let child = parent
        .activities
        .iter()
        .find_map(|activity| match activity {
            Activity::Subagent { session_id, .. } => Some(*session_id),
            _ => None,
        })
        .unwrap();
    let client = ManagedClient::connect(
        ManagedClientConfig::new(watching.state.path(), "pr-watches").unwrap(),
    )
    .await
    .unwrap();
    let sidekick = begin_sidekick(&client).await;
    for (refused, code) in [
        (child, SessionErrorCode::SubagentSession),
        (sidekick, SessionErrorCode::SidekickWorkspaceSession),
    ] {
        for method in [Method::PUT, Method::DELETE] {
            let response = watching
                .ask(
                    method,
                    &format!("/v1/sessions/{refused}/pull-requests/watch"),
                    Some(json!({ "pull_request": pull_request(7) })),
                )
                .await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let error: SessionError = response.json().await.unwrap();
            assert_eq!(error.code, code);
        }
    }
    assert_eq!(
        watching.widget.reads(),
        (0, 0),
        "nothing is read for either"
    );
    drop(client);
    watching.stop().await;
}

/// Hours of a pull request, its Session idle between: each thing that comes
/// of it starts the Provider again for one Continuation, and none is told
/// twice.
#[tokio::test]
async fn each_thing_that_comes_of_a_pull_request_wakes_its_idle_agent_once() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    let watch = watching.watch_and_let_go(session_id, &mut connected).await;
    assert_eq!(watch.until, PullRequestWatchUntil::Checks);
    assert!(watch.holding);
    assert!(watch.holding_since.is_some(), "its links say since when");
    assert_eq!(watch.checks_pending, Some(true));
    let monitoring = watching
        .session_where(session_id, "it is Monitoring", |snapshot| {
            snapshot.session.monitoring_since.is_some()
        })
        .await;
    assert_eq!(monitoring.watches.len(), 1);
    assert_eq!(monitoring.watches[0].kind, WatchKind::PullRequest);
    assert_eq!(
        monitoring.watches[0].description,
        "Watching pull request #7"
    );

    // A check fails: told, and done waiting.
    watching.widget.checks(Some("FAILURE"));
    watching.sweep().await;
    let (mut connected, turn) = watching.woken().await;
    let failed = told(&turn);
    assert!(
        failed.contains("- Checks failed on aaaaaaa:\n<pull-request-text-"),
        "{failed}"
    );
    assert!(
        failed.contains("- test https://ci.example/test"),
        "{failed}"
    );
    turn.succeed();
    let during = watching
        .session_where(session_id, "the Continuation works", |snapshot| {
            snapshot.turns.len() == 2 && !outcomes(snapshot).is_empty()
        })
        .await;
    assert_eq!(during.prompts.len(), 1, "no Prompt is made up");
    let continuation = during.turns[1].id;
    assert!(during.activities.iter().any(|activity| matches!(
        activity,
        Activity::WatchOutcome { turn_id, .. } if *turn_id == continuation
    )));
    watching.settles(session_id, &connected).await;
    let quiet = watching.listed(session_id).await;
    assert_eq!(quiet.session.monitoring_since, None);
    let watch = watched(&quiet.linked_pull_requests).expect("it is watched on");
    assert!(!watch.holding);
    assert_eq!(watch.holding_since, None);
    assert_eq!(watch.checks_pending, Some(false));
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();

    // Nothing moved, so nothing is read and nobody woken.
    let (_, whole) = watching.widget.reads();
    watching.sweep().await;
    watching.sweep().await;
    assert_eq!(watching.widget.reads().1, whole);

    // A comment, and the Agent's own beside it.
    let when = watching.moment(1);
    watching.widget.stands(|standing| {
        standing.comments = vec![
            ("me", "Mine.", when.clone()),
            ("octo", "Please <b>rename</b> this.", when),
        ];
    });
    watching.sweep().await;
    let (mut connected, turn) = watching.woken().await;
    let comment = told(&turn);
    assert!(comment.contains("- 1 new comment:"), "{comment}");
    assert!(comment.contains("- octo: \"Please rename this.\""));
    watching.finish(session_id, &connected, turn).await;
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();

    // Green, then merged.
    watching.widget.checks(Some("SUCCESS"));
    watching.sweep().await;
    let (mut connected, turn) = watching.woken().await;
    assert!(told(&turn).contains("- The one check passed on aaaaaaa."));
    watching.finish(session_id, &connected, turn).await;
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();
    watching.widget.stands(|standing| standing.state = "MERGED");
    watching.sweep().await;
    let (connected, turn) = watching.woken().await;
    assert!(told(&turn).contains("was merged as 3b2f958, so Shaman stopped watching it."));
    watching.finish(session_id, &connected, turn).await;
    let done = watching
        .session_where(session_id, "all is told", |snapshot| {
            outcomes(snapshot).len() == 4
        })
        .await;
    let outcomes = outcomes(&done);
    assert_eq!(
        outcomes
            .iter()
            .map(|(status, summary)| (*status, summary.as_str()))
            .collect::<Vec<_>>(),
        [
            (WatchOutcomeStatus::Failed, "Pull request #7: checks failed"),
            (WatchOutcomeStatus::Updated, "Pull request #7: new comments"),
            (
                WatchOutcomeStatus::Completed,
                "Pull request #7: checks passed"
            ),
            (
                WatchOutcomeStatus::Completed,
                "Pull request #7: merged, stopped watching"
            ),
        ]
    );
    assert_eq!(watched(&done.linked_pull_requests), None);
    assert_eq!(done.linked_pull_requests.len(), 1, "it stays linked");
    assert_eq!((done.turns.len(), done.session.monitoring_since), (5, None));
    watching.stop().await;
}

/// A restarted Server says at once what it waits on, and goes on watching,
/// reading the history back in only to wake the Agent.
#[tokio::test]
async fn a_watch_holds_its_session_monitoring_through_a_restart() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    let before = watching.watch_and_let_go(session_id, &mut connected).await;
    let monitoring = watching.listed(session_id).await.session.monitoring_since;
    assert!(monitoring.is_some());
    watching.restart().await;
    let listed = watching.listed(session_id).await;
    assert_eq!(listed.session.monitoring_since, monitoring);
    let after = watched(&listed.linked_pull_requests).unwrap();
    assert_eq!(
        (after.started_at, after.until, after.holding),
        (before.started_at, before.until, true)
    );

    // Two pull requests moving in one sweep wake the Agent once.
    watching.watch(session_id, 8).await;
    watching
        .listed_where(session_id, "both are read", |summary| {
            summary.linked_pull_requests.len() == 2
                && summary.linked_pull_requests.iter().all(|link| {
                    link.watch
                        .is_some_and(|watch| watch.last_checked_at.is_some())
                })
        })
        .await;
    watching.widget.checks(Some("SUCCESS"));
    watching.sweep().await;
    let (connected, turn) = watching.woken().await;
    let both = told(&turn);
    assert_eq!(turn.reports().len(), 1);
    assert!(both.contains("pull request #7 (") && both.contains("pull request #8 ("));
    assert_eq!(both.matches("Look into each item").count(), 1, "{both}");
    watching.finish(session_id, &connected, turn).await;
    watching
        .session_where(session_id, "each is recorded", |snapshot| {
            outcomes(snapshot).len() == 2
        })
        .await;
    watching.stop().await;
}

/// What moves while the Agent works steers its Turn.
#[tokio::test]
async fn what_comes_of_a_pull_request_steers_a_turn_at_work() {
    // Its Provider stays between one Turn and what it says next, with no work
    // of its own to keep it, however long the test is about it.
    let mut watching =
        Watching::start(|timings| timings.with_provider_idle_shutdown(Duration::from_secs(600)))
            .await;
    let directory = watching.directory.path().to_owned();
    let session_id = watching.begin(&directory).await;
    let (mut connected, turn) = watching.woken().await;
    turn.succeed();
    watching.watch(session_id, 7).await;
    watching
        .listed_where(session_id, "the Watch reads its baseline", |summary| {
            watched(&summary.linked_pull_requests)
                .is_some_and(|watch| watch.last_checked_at.is_some())
        })
        .await;
    watching
        .widget
        .stands(|standing| standing.mergeable = "CONFLICTING");
    watching.sweep().await;
    let steer = timeout(PROGRESS_DEADLINE, connected.next_steer())
        .await
        .expect("the Turn is steered");
    assert!(
        steer.reports()[0]
            .to_string()
            .contains("- The branch now conflicts with its base branch:\n<pull-request-text-")
    );
    steer.succeed();
    let steered = watching
        .session_where(session_id, "the Turn says so", |snapshot| {
            !outcomes(snapshot).is_empty()
        })
        .await;
    assert_eq!(steered.turns.len(), 1);
    assert_eq!(steered.turns[0].status, TurnStatus::Active);

    // Interrupting the Turn leaves the Watch: it is the Turn that was
    // stopped.
    let interrupting = watching.interrupt(session_id);
    let (status, ()) = tokio::join!(interrupting, async {
        connected.next_interrupt().await.succeed();
        connected.emit(ProviderEvent::TurnInterrupted);
    });
    assert!(status.is_success(), "{status}");
    let stopped = watching
        .listed_where(session_id, "it holds on", |summary| {
            summary.session.monitoring_since.is_some()
        })
        .await;
    assert!(watched(&stopped.linked_pull_requests).is_some());

    // Interrupting it Monitoring ends the Watch, and the Provider's with it.
    connected
        .emit_and_wait_until_observed(ProviderEvent::WatchStarted {
            watch_id: ProviderWatchId::new("build"),
            description: "cargo build".into(),
        })
        .await;
    let interrupting = watching.interrupt(session_id);
    let (status, ()) = tokio::join!(interrupting, async {
        let stop = connected.next_watches_stop().await;
        assert_eq!(stop.watches(), ["build"]);
        stop.succeed();
    });
    assert!(status.is_success(), "{status}");
    connected.emit(ProviderEvent::WatchSettled {
        watch_id: ProviderWatchId::new("build"),
        outcome: ProviderWatchOutcome::Stopped,
        woke_agent: false,
        summary: None,
    });
    let ended = watching
        .listed_where(session_id, "nothing holds it", |summary| {
            summary.session.monitoring_since.is_none()
        })
        .await;
    assert_eq!(watched(&ended.linked_pull_requests), None);
    assert_eq!(ended.linked_pull_requests.len(), 1);

    // Watched again, it tells nothing of the conflict it told already.
    watching.watch(session_id, 7).await;
    watching
        .listed_where(session_id, "it is read again", |summary| {
            watched(&summary.linked_pull_requests)
                .is_some_and(|watch| watch.last_checked_at.is_some())
        })
        .await;
    assert!(connected.try_next_turn().is_none());
    assert_eq!(
        watching.interrupt(session_id).await,
        StatusCode::NO_CONTENT,
        "with only the Server's Watch to stop, no Provider is asked"
    );
    watching
        .listed_where(session_id, "nothing holds it", |summary| {
            watched(&summary.linked_pull_requests).is_none()
                && summary.session.monitoring_since.is_none()
        })
        .await;
    watching.stop().await;
}

/// A wake that fails is tried three times, the last after a restart, and then
/// waits for the Session's next Turn, which tells it.
#[tokio::test]
async fn a_wake_that_fails_is_tried_three_times_and_then_waits_for_the_next_turn() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    watching.widget.checks(Some("FAILURE"));
    watching.sweep().await;
    let fail = async |watching: &mut Watching| {
        timeout(PROGRESS_DEADLINE, watching.provider.next_start())
            .await
            .expect("the Provider is tried")
            .fail("no such file");
    };
    // The second comes once its backoff has passed, not before.
    let failed_at = watching.clock.now();
    fail(&mut watching).await;
    timeout(PROGRESS_DEADLINE, async {
        while watching.provider.try_next_start().is_none_or(|start| {
            start.fail("no such file");
            false
        }) {
            watching.hand.advance(Duration::from_secs(5));
            watching.listed(session_id).await;
        }
    })
    .await
    .expect("the Provider is tried again");
    let waited = watching.clock.now().0 - failed_at.0;
    assert!(waited >= 30_000, "{waited}");
    // What was owed, and how often it failed, is stored.
    watching
        .session_where(session_id, "no Turn began", |snapshot| {
            snapshot.turns.len() == 1
        })
        .await;
    watching.restart().await;
    fail(&mut watching).await;
    for _ in 0..3 {
        watching.sweep().await;
    }
    assert!(
        watching.provider.try_next_start().is_none(),
        "it is given up"
    );
    let waiting = watching.listed(session_id).await;
    assert!(watched(&waiting.linked_pull_requests).is_some());

    let _: Value = watching
        .answer(
            Method::POST,
            &format!("/v1/sessions/{session_id}/prompts"),
            Some(admitted("How is it going?")),
        )
        .await;
    let (connected, turn) = watching.woken().await;
    assert_eq!(turn.prompt(), "How is it going?");
    assert!(
        turn.reports()[0].to_string().contains("- Checks failed on"),
        "{:?}",
        turn.reports()
    );
    watching.finish(session_id, &connected, turn).await;
    let told = watching
        .session_where(session_id, "the Turn says so", |snapshot| {
            !outcomes(snapshot).is_empty()
        })
        .await;
    assert_eq!(outcomes(&told).len(), 1);
    watching.stop().await;
}

/// A Turn its Provider would not take says nothing of what it was begun for:
/// that stands once, in the Turn that told the Agent.
#[tokio::test]
async fn a_turn_its_provider_refuses_records_no_watch_outcome() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    watching.widget.checks(Some("FAILURE"));
    watching.sweep().await;
    let (mut connected, turn) = watching.woken().await;
    turn.fail("overloaded");
    let refused = watching
        .session_where(session_id, "the Turn fails", |snapshot| {
            snapshot.turns.len() == 2 && snapshot.turns[1].status == TurnStatus::Failed
        })
        .await;
    assert_eq!(outcomes(&refused), []);
    timeout(PROGRESS_DEADLINE, async {
        loop {
            watching.hand.advance(Duration::from_secs(5));
            if let Some(turn) = connected.try_next_turn() {
                assert!(told(&turn).contains("- Checks failed on"));
                turn.succeed();
                return;
            }
            watching.listed(session_id).await;
        }
    })
    .await
    .expect("the Agent is woken again");
    watching.settles(session_id, &connected).await;
    let told = watching
        .session_where(session_id, "the Turn says so", |snapshot| {
            !outcomes(snapshot).is_empty()
        })
        .await;
    assert_eq!(told.turns.len(), 3);
    assert!(matches!(
        &told.activities.iter().rfind(|activity| matches!(activity, Activity::WatchOutcome { .. })),
        Some(Activity::WatchOutcome { turn_id, .. }) if *turn_id == told.turns[2].id
    ));
    assert_eq!(outcomes(&told).len(), 1);
    watching.stop().await;
}

#[tokio::test]
async fn a_provider_turned_off_has_nobody_to_wake_and_ends_the_watch() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    let response = watching
        .ask(
            Method::POST,
            "/v1/settings",
            Some(
                serde_json::to_value(SettingMutation::ProviderClaudeEnabled { value: Some(false) })
                    .unwrap(),
            ),
        )
        .await;
    assert!(response.status().is_success(), "{}", response.status());
    watching.widget.checks(Some("FAILURE"));
    watching.sweep().await;
    let ended = watching
        .listed_where(session_id, "the Watch ends", |summary| {
            watched(&summary.linked_pull_requests).is_none()
        })
        .await;
    assert_eq!(ended.session.monitoring_since, None);
    assert!(watching.provider.try_next_start().is_none());
    watching.stop().await;
}

#[tokio::test]
async fn a_session_set_aside_is_watched_for_no_more() {
    let mut watching =
        Watching::with_settings(|timings| timings, r#"{ "sidebar": { "autoSettle": 2 } }"#).await;
    let (by_hand, mut connected) = watching.idle().await;
    watching.watch_and_let_go(by_hand, &mut connected).await;
    let _: Value = watching
        .answer(
            Method::POST,
            &format!("/v1/sessions/{by_hand}/settlement"),
            Some(json!({ "settled": true })),
        )
        .await;
    let settled = watching.listed(by_hand).await;
    assert_eq!(watched(&settled.linked_pull_requests), None);
    assert_eq!(settled.session.monitoring_since, None);

    // Left alone, one that holds nothing ends on its own, and one that does
    // never does.
    let (quiet, mut first) = watching.idle().await;
    let (holding, mut second) = watching.idle().await;
    watching.widget.checks(Some("SUCCESS"));
    watching.watch_and_let_go(quiet, &mut first).await;
    watching.watch_until(holding, 7, Some("merged")).await;
    timeout(PROGRESS_DEADLINE, second.next_shutdown())
        .await
        .unwrap();
    watching.sweep().await;
    assert!(watched(&watching.listed(quiet).await.linked_pull_requests).is_some());
    watching.hand.advance(Duration::from_secs(2 * 24 * 60 * 60));
    watching
        .listed_where(quiet, "the abandoned Watch ends", |summary| {
            watched(&summary.linked_pull_requests).is_none()
        })
        .await;
    let held = watching.listed(holding).await;
    assert!(watched(&held.linked_pull_requests).is_some_and(|watch| watch.holding));
    watching.stop().await;
}

/// Every watched pull request of a host is asked for in one request, and read
/// whole only where it moved or half an hour has passed.
#[tokio::test]
async fn a_sweep_asks_for_every_pull_request_at_once_and_reads_only_what_moved() {
    let mut watching = Watching::start(|timings| timings).await;
    watching.widget.checks(Some("SUCCESS"));
    let (first, _one) = watching.idle().await;
    let (second, _other) = watching.idle().await;
    for (session_id, number) in [(first, 7), (first, 8), (second, 8)] {
        watching.watch(session_id, number).await;
    }
    for (session_id, links) in [(first, 2), (second, 1)] {
        watching
            .listed_where(session_id, "every baseline is read", |summary| {
                summary.linked_pull_requests.len() == links
                    && summary
                        .linked_pull_requests
                        .iter()
                        .all(|link| link.watch.is_some_and(|watch| !watch.holding))
            })
            .await;
    }
    let (fingerprints, whole) = watching.widget.reads();
    for swept in 1..=3 {
        watching.sweep().await;
        assert_eq!(
            watching.widget.reads(),
            (fingerprints + swept, whole),
            "one request a sweep"
        );
    }
    let batch = watching
        .widget
        .fake
        .graphql_requests()
        .into_iter()
        .rfind(|request| request.query.contains("checkRunCountsByState"))
        .unwrap();
    assert_eq!(batch.fields.len(), 2, "each pull request once");
    watching.hand.advance(Duration::from_secs(30 * 60));
    watching
        .until("both are read whole again", || {
            watching.widget.reads().1 > whole
        })
        .await;
    watching.stop().await;
}

/// Checks still running are believed no longer than five minutes, however
/// still their counts stand and however often the host says of its workflow
/// runs that nothing changed.
#[tokio::test]
async fn checks_still_running_are_read_whole_again_past_five_minutes() {
    let runs = "/repos/acme/widget/actions/runs";
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    let fake = &watching.widget.fake;
    assert_eq!(fake.rest_calls_to(Method::GET, runs), 1);
    // What it would say now, were it not still saying that nothing changed.
    fake.on(
        Method::GET,
        runs,
        FakeResponse::json(json!({ "workflow_runs": [{
            "id": 5, "name": "Deploy", "status": "completed", "conclusion": "action_required",
            "event": "pull_request", "head_branch": "fix", "pull_requests": [],
            "html_url": "https://github.com/acme/widget/actions/runs/5",
        }] }))
        .with_etag("\"anew\""),
    );
    for _ in 0..3 {
        watching.sweep().await;
    }
    let (connected, turn) = watching.woken().await;
    let waiting = told(&turn);
    assert!(
        waiting.contains("- Checks are waiting for approval or action from a maintainer"),
        "{waiting}"
    );
    let asked = watching
        .widget
        .fake
        .requests_to_path(runs)
        .iter()
        .map(|request| {
            (
                request.header("if-none-match").is_some(),
                request.status.as_u16(),
            )
        })
        .collect::<Vec<_>>();
    // As the Watch started, and then at the third sweep alone: told nothing
    // had changed, and asked again all the same.
    assert_eq!(asked, [(false, 200), (true, 304), (false, 200)]);
    watching.finish(session_id, &connected, turn).await;
    watching.stop().await;
}

/// What is said is told by when the host says it was, whose clock may stand
/// well apart from this Server's.
#[tokio::test]
async fn a_comment_is_told_though_the_hosts_clock_runs_behind() {
    const BEHIND: Duration = Duration::from_secs(10 * 60);
    let mut watching = Watching::start(|timings| timings).await;
    watching.widget.fake.dates_answers_by(|| {
        (time::OffsetDateTime::now_utc() - BEHIND)
            .format(time::macros::format_description!(
                "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
            ))
            .unwrap()
    });
    let before = moment(watching.clock.now().0 / 1_000 - BEHIND.as_secs() - 60);
    let since = moment(watching.clock.now().0 / 1_000 - BEHIND.as_secs() + 60);
    watching
        .widget
        .stands(|standing| standing.comments = vec![("octo", "Long since.", before.clone())]);
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    watching.widget.stands(|standing| {
        standing.comments.push(("octo", "Just now.", since));
    });
    watching.sweep().await;
    let (connected, turn) = watching.woken().await;
    let said = told(&turn);
    assert!(said.contains("- 1 new comment:"), "{said}");
    assert!(said.contains("Just now."), "{said}");
    watching.finish(session_id, &connected, turn).await;
    watching.stop().await;
}

/// A review's thread is read to its end before anything said is taken for
/// told, however many pages it runs to.
#[tokio::test]
async fn a_reply_on_the_last_page_of_a_thread_is_told() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    let when = watching.moment(60);
    watching
        .widget
        .stands(|standing| standing.long_thread = Some(when));
    watching.sweep().await;
    let (connected, turn) = watching.woken().await;
    let said = told(&turn);
    assert!(
        said.contains("- octo on src/lib.rs: \"Still wrong here.\""),
        "{said}"
    );
    watching.finish(session_id, &connected, turn).await;
    watching.stop().await;
}

#[tokio::test]
async fn a_pull_request_refused_eight_times_is_given_up_and_the_agent_told_why() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    let answers = Arc::new(Mutex::new(None::<FakeResponse>));
    let answering = Arc::clone(&answers);
    watching
        .widget
        .fake
        .on_graphql_request(move |_| answering.lock().unwrap().clone());
    let says = |response: FakeResponse| *answers.lock().unwrap() = Some(response);
    let asked = || watching.widget.fake.graphql_requests().len();
    // A host that fails is waited for however long it takes.
    says(FakeResponse::status(502));
    for _ in 0..10 {
        let before = asked();
        watching.hand.advance(SWEEP);
        watching
            .until("the host is asked twice", || asked() >= before + 2)
            .await;
    }
    says(FakeResponse::bad_credentials());
    for refusal in 1..=8 {
        assert!(
            watched(&watching.listed(session_id).await.linked_pull_requests).is_some(),
            "{refusal}"
        );
        let before = asked();
        watching.hand.advance(SWEEP);
        watching
            .until("the host is asked twice", || asked() >= before + 2)
            .await;
    }
    let (connected, turn) = watching.woken().await;
    let given_up = told(&turn);
    assert!(
        given_up.contains("8 times in a row, as it refused the credential."),
        "{given_up}"
    );
    watching.finish(session_id, &connected, turn).await;
    let ended = watching
        .session_where(session_id, "it is watched no more", |snapshot| {
            watched(&snapshot.linked_pull_requests).is_none()
        })
        .await;
    assert_eq!(outcomes(&ended)[0].0, WatchOutcomeStatus::Failed);
    watching.stop().await;
}

/// While a host asks to be left alone nothing is asked of it, and a pull
/// request already seen merged is told of all the same.
#[tokio::test]
async fn a_paused_host_is_not_asked_and_counts_for_nothing() {
    let mut watching = Watching::start(|timings| timings).await;
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    // How often it has said so, for as long as it does.
    let refused = Arc::new(Mutex::new(Some(0)));
    let answering = Arc::clone(&refused);
    watching.widget.fake.on_graphql_request(move |_| {
        let mut refused = answering.lock().unwrap();
        *refused.as_mut()? += 1;
        Some(FakeResponse::secondary_rate_limit(60 * 60))
    });
    watching.hand.advance(SWEEP);
    watching
        .until("the host says to wait", || {
            *refused.lock().unwrap() > Some(0)
        })
        .await;
    for _ in 0..10 {
        watching.hand.advance(SWEEP);
        let listed = watching.listed(session_id).await;
        assert!(watched(&listed.linked_pull_requests).is_some());
    }
    assert_eq!(refused.lock().unwrap().take(), Some(1));
    watching.widget.checks(Some("SUCCESS"));
    watching.hand.advance(Duration::from_secs(60 * 60));
    let (_connected, turn) = watching.woken().await;
    assert!(told(&turn).contains("check passed"));
    watching.stop().await;
}

/// The Agent is told nothing of a merge it just made, but hears of one it
/// left to land by itself.
#[tokio::test]
async fn a_merge_the_agent_made_itself_ends_the_watch_in_silence() {
    let mut watching = Watching::start(|timings| timings).await;
    watching.widget.checks(Some("SUCCESS"));
    let (session_id, mut connected) = watching.idle().await;
    watching.watch_and_let_go(session_id, &mut connected).await;
    let prompt = async |watching: &mut Watching| {
        let _: Value = watching
            .answer(
                Method::POST,
                &format!("/v1/sessions/{session_id}/prompts"),
                Some(admitted("Merge it")),
            )
            .await;
        let (connected, turn) = watching.woken().await;
        turn.succeed();
        connected
    };
    let run = async |connected: &ControlledProviderSession, id: &str, command: &str| {
        let activity_id = shaman::provider::ProviderActivityId::new(id);
        connected
            .emit_and_wait_until_observed(ProviderEvent::CommandStarted {
                activity_id: activity_id.clone(),
                command: command.to_owned(),
                cwd: None,
                read: None,
            })
            .await;
        connected.emit(ProviderEvent::CommandCompleted {
            activity_id,
            status: ProviderCommandStatus::Completed,
            exit_status: Some(0),
        });
    };
    let mut connected = prompt(&mut watching).await;
    let (_, whole) = watching.widget.reads();
    run(&connected, "auto", "gh pr merge 7 --auto --squash").await;
    watching
        .until("the pull request is read at once", || {
            watching.widget.reads().1 > whole
        })
        .await;
    connected.emit(ProviderEvent::TurnCompleted);
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();
    watching.widget.stands(|standing| standing.state = "MERGED");
    watching.sweep().await;
    let (mut connected, turn) = watching.woken().await;
    assert!(told(&turn).contains("was merged"));
    watching.finish(session_id, &connected, turn).await;
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();

    watching.widget.stands(|standing| standing.state = "OPEN");
    watching.watch(session_id, 8).await;
    watching
        .listed_where(session_id, "the next is read", |summary| {
            summary
                .linked_pull_requests
                .iter()
                .any(|link| link.watch.is_some_and(|watch| !watch.holding))
        })
        .await;
    let mut connected = prompt(&mut watching).await;
    watching.widget.stands(|standing| standing.state = "MERGED");
    run(&connected, "now", "sh -c \"gh pr merge 8 --squash\"").await;
    watching
        .listed_where(session_id, "the Watch ends at once", |summary| {
            summary
                .linked_pull_requests
                .iter()
                .all(|link| link.watch.is_none())
        })
        .await;
    assert!(connected.try_next_steer().is_none());
    let after = watching
        .session_where(session_id, "the Turn works on", |snapshot| {
            !snapshot.turns.is_empty()
        })
        .await;
    assert_eq!(outcomes(&after).len(), 1);
    watching.stop().await;
}

#[tokio::test]
async fn a_person_watches_retargets_and_stops_watching() {
    let mut watching = Watching::start(|timings| timings).await;
    watching.widget.checks(Some("SUCCESS"));
    let (session_id, _connected) = watching.idle().await;
    let path = format!("/v1/sessions/{session_id}/pull-requests/watch");
    let answer = watching.watch(session_id, 7).await;
    assert_eq!(answer.already_ended_state, None);
    let link = &answer.linked_pull_requests[0];
    assert!(link.watch.unwrap().holding, "until it has read anything");
    assert_eq!(link.snapshot.as_ref().unwrap().title, "Fix it");
    watching
        .listed_where(session_id, "finished checks hold nothing", |summary| {
            summary.session.monitoring_since.is_none()
        })
        .await;
    // Until merged, it holds again, its wait counted from now.
    let merged = watching.watch_until(session_id, 7, Some("merged")).await;
    let watch = merged.linked_pull_requests[0].watch.unwrap();
    assert_eq!(watch.until, PullRequestWatchUntil::Merged);
    assert!(watch.holding);
    let held = watching.listed(session_id).await;
    assert!(held.session.monitoring_since.unwrap() > watch.started_at);
    // Asked again with nothing said of it, it goes on as it was.
    let again = watching.watch(session_id, 7).await;
    assert_eq!(again.linked_pull_requests[0].watch, Some(watch));

    let unread = watching
        .ask(
            Method::PUT,
            &path,
            Some(json!({ "pull_request": pull_request(7), "until": "approved" })),
        )
        .await;
    assert_eq!(unread.status(), StatusCode::BAD_REQUEST);
    // As its Client asks.
    let client = ManagedClient::connect(
        ManagedClientConfig::new(watching.state.path(), "pr-watches").unwrap(),
    )
    .await
    .unwrap();
    let commands = client.session_commands();
    let named = serde_json::from_value::<PullRequestRef>(pull_request(7)).unwrap();
    let asked = commands
        .watch_pull_request(
            session_id,
            &WatchPullRequestRequest {
                pull_request: named.clone(),
                until: Some(PullRequestWatchUntil::Checks),
            },
        )
        .await
        .unwrap();
    assert!(!asked.linked_pull_requests[0].watch.unwrap().holding);
    let ended = commands
        .unwatch_pull_request(
            session_id,
            &UnwatchPullRequestRequest {
                pull_request: named,
            },
        )
        .await
        .unwrap();
    drop(client);
    assert_eq!(ended.linked_pull_requests.len(), 1);
    assert_eq!(ended.linked_pull_requests[0].watch, None);
    assert_eq!(
        watching.listed(session_id).await.session.monitoring_since,
        None
    );

    // One that has ended is answered as such, with nothing linked.
    watching.widget.stands(|standing| standing.state = "CLOSED");
    let closed = watching.watch(session_id, 9).await;
    assert_eq!(closed.already_ended_state, Some(PullRequestState::Closed));
    assert_eq!(closed.linked_pull_requests.len(), 1);

    // Unlinking one stops its Watch, and what it remembered goes with it.
    watching.widget.stands(|standing| standing.state = "OPEN");
    watching.watch_until(session_id, 7, Some("merged")).await;
    let _: SessionPullRequestLinks = watching
        .answer(
            Method::DELETE,
            &format!("/v1/sessions/{session_id}/pull-requests"),
            Some(json!({ "pull_request": pull_request(7) })),
        )
        .await;
    let unlinked = watching.listed(session_id).await;
    assert!(unlinked.linked_pull_requests.is_empty());
    assert_eq!(unlinked.session.monitoring_since, None);
    watching.stop().await;
}

fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args([
            "-c",
            "user.name=Shaman Test",
            "-c",
            "user.email=shaman@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A Repository's Worktrees on the branches `fix` and `spare`, to be marked as
/// Managed once a Session works in each: one no Session does is Reclaimed at
/// once.
fn worktrees(root: &Path) -> [PathBuf; 2] {
    let main = shaman::paths::canonical(root).unwrap().join("main");
    std::fs::create_dir(&main).unwrap();
    git(&main, &["init", "--quiet", "-b", "main"]);
    git(
        &main,
        &["commit", "--quiet", "--allow-empty", "-m", "begin"],
    );
    ["fix", "spare"].map(|branch| {
        let managed = main.join(".worktrees").join(branch);
        let path = managed.to_str().unwrap();
        git(&main, &["worktree", "add", "--quiet", "-b", branch, path]);
        managed
    })
}

/// A Turn that moves its branch has its pull request read as it ends, the
/// Watch waiting for what the new head's checks come to from there; and a
/// Worktree Reclaimed under a quiet Watch is brought back for its Agent.
#[tokio::test]
async fn a_worktree_s_branch_is_followed_and_its_worktree_brought_back() {
    let mut watching = Watching::start(|timings| {
        timings
            .with_worktree_reclaim_startup_delay(Duration::from_millis(50))
            .with_worktree_reclaim_interval(Duration::from_millis(50))
            .with_worktree_reclaim_day(Duration::from_millis(100))
    })
    .await;
    let [managed, spare] = worktrees(watching.directory.path());
    watching.widget.checks(Some("SUCCESS"));
    let session_id = watching.begin(&managed).await;
    mark_managed(&managed);
    let (mut connected, turn) = watching.woken().await;
    turn.succeed();
    watching.watch(session_id, 7).await;
    watching
        .listed_where(session_id, "the Watch reads its baseline", |summary| {
            watched(&summary.linked_pull_requests)
                .is_some_and(|watch| watch.checks_pending == Some(false))
        })
        .await;
    git(
        &managed,
        &["commit", "--quiet", "--allow-empty", "-m", "fix it"],
    );
    let head = git(&managed, &["rev-parse", "HEAD"]);
    watching.widget.checks(None);
    watching.widget.stands(|standing| standing.head = head);
    connected.emit(ProviderEvent::TurnCompleted);
    let held = watching
        .listed_where(session_id, "the new head's checks hold it", |summary| {
            watched(&summary.linked_pull_requests)
                .is_some_and(|watch| watch.checks_pending == Some(true))
                && summary.session.monitoring_since.is_some()
        })
        .await;
    let watch = watched(&held.linked_pull_requests).unwrap();
    assert!(
        held.session.monitoring_since.unwrap() > watch.started_at,
        "a fresh push counts a fresh wait"
    );
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();
    // Held, its Worktree stands however long ago it was last used: longer
    // than one Reclaimed beside it, of a Session that watches nothing.
    let beside = watching.begin(&spare).await;
    mark_managed(&spare);
    let (other, turn) = watching.woken().await;
    watching.finish(beside, &other, turn).await;
    watching
        .until("the Worktree beside it is Reclaimed", || !spare.exists())
        .await;
    assert!(managed.is_dir());

    watching.widget.checks(Some("SUCCESS"));
    watching.sweep().await;
    let (mut connected, turn) = watching.woken().await;
    watching.finish(session_id, &connected, turn).await;
    timeout(PROGRESS_DEADLINE, connected.next_shutdown())
        .await
        .unwrap();
    watching
        .until("the quiet Session's Worktree is Reclaimed", || {
            !managed.exists()
        })
        .await;
    watching.widget.checks(Some("FAILURE"));
    watching.sweep().await;
    let start = timeout(PROGRESS_DEADLINE, watching.provider.next_start())
        .await
        .expect("the Agent is woken");
    assert_eq!(start.execution_directory(), managed);
    assert!(managed.is_dir(), "its Worktree is back before it is");
    watching.stop().await;
}

/// A stacked git action's push has the pull request its branch is the head of
/// read at once, by the name the branch has on GitHub, with no sweep come due
/// and no Turn ended; one that moves nothing there leaves its Watch alone.
#[tokio::test]
async fn a_stacked_push_has_its_pull_request_read_at_once() {
    let mut watching = Watching::start(|timings| timings).await;
    let root = shaman::paths::canonical(watching.directory.path()).unwrap();
    let (origin, main) = (root.join("origin.git"), root.join("main"));
    std::fs::create_dir(&main).unwrap();
    git(&root, &["init", "--quiet", "--bare", "origin.git"]);
    git(&main, &["init", "--quiet", "-b", "main"]);
    let commit = |subject| {
        git(
            &main,
            &["commit", "--quiet", "--allow-empty", "-m", subject],
        );
    };
    commit("begin");
    let github = "https://github.com/acme/widget.git";
    let origin = origin.to_str().unwrap().replace('\\', "/");
    git(
        &main,
        &["config", &format!("url.{origin}.insteadOf"), github],
    );
    git(&main, &["remote", "add", "origin", github]);
    // As a pull request is checked out: under a name of its own here.
    git(&main, &["switch", "--quiet", "-c", "pr/7-fix"]);
    for (key, value) in [
        ("remote", "origin"),
        ("merge", "refs/heads/fix"),
        ("shaman-pull-request", "7"),
    ] {
        git(&main, &["config", &format!("branch.pr/7-fix.{key}"), value]);
    }
    assert!(watching.push(&main).await, "the branch is new there");

    watching.widget.checks(Some("SUCCESS"));
    let session_id = watching.begin(&main).await;
    let (connected, turn) = watching.woken().await;
    watching.finish(session_id, &connected, turn).await;
    watching.watch(session_id, 7).await;
    let read = watching
        .listed_where(session_id, "the Watch reads its baseline", |summary| {
            watched(&summary.linked_pull_requests)
                .is_some_and(|watch| watch.checks_pending == Some(false))
                && summary.session.monitoring_since.is_none()
        })
        .await;

    watching.widget.checks(None);
    assert!(!watching.push(&main).await, "nothing is new there");
    let left = watching.listed(session_id).await;
    assert_eq!(
        watched(&left.linked_pull_requests),
        watched(&read.linked_pull_requests)
    );
    assert_eq!(left.session.monitoring_since, None);

    commit("fix it");
    let head = git(&main, &["rev-parse", "HEAD"]);
    watching.widget.stands(|standing| standing.head = head);
    assert!(watching.push(&main).await);
    let held = watching
        .listed_where(session_id, "the new head's checks hold it", |summary| {
            watched(&summary.linked_pull_requests)
                .is_some_and(|watch| watch.checks_pending == Some(true))
        })
        .await;
    assert!(held.session.monitoring_since.is_some());
    watching.stop().await;
}

/// A person asking what a pull request's checks are is told each by its name,
/// and one who asks only how it stands is not.
#[tokio::test]
async fn a_pull_requests_checks_are_listed_by_name_where_they_are_asked_for() {
    let mut watching = Watching::start(|timings| timings).await;
    watching.widget.stands(|standing| {
        standing.checks = vec![
            ("build / linux", "IN_PROGRESS", None),
            ("lint", "COMPLETED", Some("FAILURE")),
            ("docs", "COMPLETED", Some("SKIPPED")),
        ];
    });
    for include_checks in [None, Some(true)] {
        let mut body = json!({ "pull_requests": [pull_request(7)] });
        if let Some(include_checks) = include_checks {
            body["include_checks"] = json!(include_checks);
        }
        let answer = watching
            .ask(Method::POST, "/v1/pull-requests/statuses", Some(body))
            .await;
        assert_eq!(answer.status(), StatusCode::OK);
        let statuses: PullRequestStatuses = answer.json().await.unwrap();
        let status = &statuses.statuses[0];
        assert_eq!(status.snapshot.as_ref().unwrap().title, "Fix it");
        let listed = status.checks.as_ref().map(|checks| {
            checks
                .iter()
                .map(|check| (check.name.as_str(), check.state, check.url.as_deref()))
                .collect::<Vec<_>>()
        });
        let expected = include_checks.map(|_| {
            vec![
                (
                    "build / linux",
                    PullRequestCheckState::Pending,
                    Some("https://ci.example/build / linux"),
                ),
                (
                    "docs",
                    PullRequestCheckState::Skipped,
                    Some("https://ci.example/docs"),
                ),
                (
                    "lint",
                    PullRequestCheckState::Failure,
                    Some("https://ci.example/lint"),
                ),
            ]
        });
        assert_eq!(listed, expected);
    }
    // Listing them looks no further than at the checks, and they are asked of
    // the host again only once they may have moved.
    let asked = |watching: &Watching| {
        assert_eq!(watching.widget.fake.rest_calls_to(Method::GET, "/user"), 0);
        watching.widget.fake.graphql_requests().len()
    };
    let named = |numbers: std::ops::RangeInclusive<u64>| {
        json!({
            "pull_requests": numbers.map(pull_request).collect::<Vec<_>>(),
            "include_checks": true,
        })
    };
    let before = asked(&watching);
    let ask = async |watching: &Watching, body: Value| {
        watching
            .ask(Method::POST, "/v1/pull-requests/statuses", Some(body))
            .await
            .json::<PullRequestStatuses>()
            .await
            .unwrap()
    };
    ask(&watching, named(7..=7)).await;
    assert_eq!(asked(&watching), before, "they are fresh still");
    watching.hand.advance(Duration::from_secs(16));
    ask(&watching, named(7..=7)).await;
    assert_eq!(asked(&watching), before + 1);

    // However many are named, so many are read at once, and so many listed.
    let before = asked(&watching);
    let many = ask(&watching, named(100..=124)).await;
    let listed = many
        .statuses
        .iter()
        .filter(|status| status.checks.is_some())
        .count();
    assert_eq!((many.statuses.len(), listed), (25, 20));
    assert!(many.statuses.iter().all(|status| status.snapshot.is_some()));
    let at_once = watching.widget.fake.graphql_requests()[before..]
        .iter()
        .map(|request| request.query.matches("detailsUrl").count())
        .collect::<Vec<_>>();
    assert!(at_once.iter().all(|read| *read <= 4), "{at_once:?}");
    watching.stop().await;
}
