//! What the suites here share: a clone of a bare `origin` GitHub's own URL
//! reaches through `url.<base>.insteadOf`, with hooks run by
//! `shaman-test-stub`, and a Server over it with two Provider doubles and a
//! fake GitHub.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::StreamExt as _;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::{
    protocol::{
        AgentId, AgentIdentity, AgentSelection, CreateSessionRequest, ExecutionDirectory,
        GIT_ACTION_EVENT, GIT_STACKED_ACTIONS_PATH, GitActionError, GitActionEvent,
        GitActionEventKind, GitActionId, GitActionOutcome, GitActionPhase, InitialPrompt,
        ModelAvailability, ModelDescriptor, ModelId, PromptId, ProviderId, ProviderUnavailability,
        SessionError, SessionErrorCode, SessionId, SessionSnapshot, StackedGitActionStarted,
        git_stacked_action_cancel_path, git_stacked_action_events_path,
    },
    provider::ProviderEvent,
    server::{RunningServer, ServerConfig, ServerTimings},
    source_control::GitSourceControl,
};
use tokio::time::timeout;

use crate::{
    github::forge::access_to,
    support::{
        PROGRESS_DEADLINE,
        enabled_server::spawn_with_source_control,
        fake_github::{FakeGithub, FakeResponse, Flavor, GraphqlField},
        loopback_client, named_events,
        provider::{ControlledProvider, ControlledProviderSession},
        test_stub::HookScenario,
    },
};

pub const ORIGIN_URL: &str = "https://github.com/me/widget.git";

pub fn spelled(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A user's clone of `origin`, on `main`, one commit in, and the hooks its
/// Git runs.
pub struct UserClone {
    _temporary: tempfile::TempDir,
    pub root: PathBuf,
    config: PathBuf,
    pub origin: PathBuf,
    pub main: PathBuf,
    pub hooks: HookScenario,
}

impl UserClone {
    pub fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = shaman::paths::canonical(temporary.path()).unwrap();
        let config = root.join("gitconfig");
        let hooks = HookScenario::new();
        let this = Self {
            origin: root.join("origin.git"),
            main: root.join("main"),
            _temporary: temporary,
            config,
            hooks,
            root,
        };
        crate::support::git_fixture::materialize_cached(
            "git-actions-user-clone-v1",
            &this.root,
            |staging| {
                let staging_root = crate::support::git_fixture::canonical_dir(staging);
                let staging_config = staging_root.join("gitconfig");
                let staging_origin = staging_root.join("origin.git");
                let staging_seed = staging_root.join("seed");
                let staging_main = staging_root.join("main");
                let cfg_body = format!(
                    "[user]\n\tname = Shaman Test\n\temail = shaman@example.invalid\n\
                 [commit]\n\tgpgsign = false\n\
                 [init]\n\tdefaultBranch = main\n\
                 [core]\n\tautocrlf = false\n\
                 [url \"{}\"]\n\tinsteadOf = {ORIGIN_URL}\n",
                    spelled(&staging_origin)
                );
                std::fs::write(&staging_config, cfg_body).unwrap();
                let run_git = |dir: &Path, args: &[&str]| {
                    let mut cmd = Command::new("git");
                    cmd.arg("-C")
                        .arg(dir)
                        .args(["-c", "core.hooksPath=/shaman-no-hooks"])
                        .args(args)
                        .env("GIT_CONFIG_GLOBAL", &staging_config)
                        .env("GIT_CONFIG_NOSYSTEM", "1")
                        .env("GIT_TERMINAL_PROMPT", "0");
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt as _;
                        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                        cmd.creation_flags(CREATE_NO_WINDOW);
                    }
                    let output = cmd.output().unwrap();
                    assert!(
                        output.status.success(),
                        "git {args:?}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                };
                run_git(
                    &staging_root,
                    &["init", "--quiet", "-b", "main", &spelled(&staging_seed)],
                );
                std::fs::write(staging_seed.join("README.md"), "widget\n").unwrap();
                run_git(&staging_seed, &["add", "README.md"]);
                run_git(
                    &staging_seed,
                    &["commit", "--quiet", "-m", "begin the widget"],
                );
                run_git(
                    &staging_root,
                    &[
                        "clone",
                        "--quiet",
                        "--bare",
                        &spelled(&staging_seed),
                        &spelled(&staging_origin),
                    ],
                );
                run_git(
                    &staging_root,
                    &["clone", "--quiet", ORIGIN_URL, &spelled(&staging_main)],
                );
                // Remove template-only artifacts so only the relocatable repos are copied per test.
                let _ = std::fs::remove_dir_all(&staging_seed);
                let _ = std::fs::remove_file(&staging_config);
            },
        );
        let cfg_body = format!(
            "[user]\n\tname = Shaman Test\n\temail = shaman@example.invalid\n\
             [commit]\n\tgpgsign = false\n\
             [init]\n\tdefaultBranch = main\n\
             [core]\n\tautocrlf = false\n\thooksPath = {}\n\
             [url \"{}\"]\n\tinsteadOf = {ORIGIN_URL}\n",
            spelled(&this.hooks.hooks_path()),
            spelled(&this.origin),
        );
        std::fs::write(&this.config, cfg_body).unwrap();
        this
    }

    /// Git as the test runs it, with no hooks of its own.
    pub fn git(&self, directory: &Path, args: &[&str]) -> String {
        let (ok, said) = self.try_git(directory, args);
        assert!(ok, "git {args:?}: {said}");
        said
    }

    fn command(&self, directory: &Path, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(directory)
            .args(["-c", "core.hooksPath=/shaman-no-hooks"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", &self.config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        // A test that gave up its console has Windows open a window for a Git
        // it starts, which whatever becomes of that window then ends.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;

            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        command
    }

    pub fn try_git(&self, directory: &Path, args: &[&str]) -> (bool, String) {
        let output = self.command(directory, args).output().unwrap();
        let said = if output.status.success() {
            output.stdout
        } else {
            output.stderr
        };
        let said = String::from_utf8_lossy(&said).trim_end().to_owned();
        if output.status.success() {
            (true, said)
        } else {
            // One ended from outside says nothing of itself but this.
            (false, format!("{said} ({})", output.status))
        }
    }

    /// Has the clone itself say what the configuration its tests run Git with
    /// does, for a Server given none of it.
    pub fn configure_locally(&self) {
        let hooks = spelled(&self.hooks.hooks_path());
        for (key, value) in [
            ("user.name", "Shaman Test"),
            ("user.email", "shaman@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", hooks.as_str()),
        ] {
            self.git(&self.main, &["config", "--local", key, value]);
        }
    }

    /// Has `hook` run `body` in the shell Git runs its hooks in.
    pub fn sh_hook(&self, hook: &str, body: &str) {
        let path = self.hooks.hooks_path().join(hook);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh
{body}
"
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    pub fn write(&self, file: &str, contents: &str) {
        let path = self.main.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// Commits `file` by hand, saying `subject`.
    pub fn commit(&self, file: &str, subject: &str) -> String {
        self.write(file, subject);
        self.git(&self.main, &["add", "--", file]);
        self.git(&self.main, &["commit", "--quiet", "-m", subject]);
        self.head()
    }

    pub fn head(&self) -> String {
        self.git(&self.main, &["rev-parse", "HEAD"])
    }

    pub fn branch(&self) -> String {
        self.git(&self.main, &["symbolic-ref", "--short", "HEAD"])
    }

    pub fn status(&self) -> String {
        let status = ["status", "--porcelain", "--untracked-files=all"];
        let said = self.git(&self.main, &status);
        // Told again by an index dated before every file, which has Git read
        // each: a change it was misled about is one a test is to hear of.
        let apart = tempfile::tempdir().unwrap();
        let index = apart.path().join("index");
        let own = self.git(
            &self.main,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"],
        );
        if std::fs::copy(own, &index).is_ok() {
            std::fs::File::options()
                .write(true)
                .open(&index)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
                .unwrap();
            let read = self.by_index(&index, &status);
            assert_eq!(said, read, "Git takes no change for none");
        }
        said
    }

    fn by_index(&self, index: &Path, args: &[&str]) -> String {
        let mut command = self.command(&self.main, args);
        let output = command.env("GIT_INDEX_FILE", index).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// Every file the last commit holds, with what is in it.
    pub fn tree(&self) -> std::collections::BTreeMap<String, String> {
        self.git(&self.main, &["ls-tree", "-r", "-z", "--name-only", "HEAD"])
            .split_terminator('\0')
            .map(|file| {
                let held = self.git(&self.main, &["show", &format!("HEAD:{file}")]);
                (file.to_owned(), held)
            })
            .collect()
    }

    /// The files the last commit changed, each held to be there as it stands
    /// in the Worktree.
    pub fn committed(&self) -> Vec<String> {
        let tree = self.tree();
        self.git(
            &self.main,
            &[
                "show",
                "--format=",
                "-z",
                "--name-only",
                "--no-renames",
                "HEAD",
            ],
        )
        .split_terminator('\0')
        .map(|file| {
            let stands = std::fs::read_to_string(self.main.join(file)).ok();
            assert_eq!(
                tree.get(file).map(String::as_str),
                stands.as_deref().map(str::trim_end),
                "{file} is committed as it stands"
            );
            file.to_owned()
        })
        .collect()
    }

    /// `files`, as [`Self::tree`] says a commit holds them.
    pub fn holding(files: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        files
            .iter()
            .map(|(file, held)| ((*file).to_owned(), (*held).to_owned()))
            .collect()
    }

    /// Where `branch` stands in `origin`, if it is there.
    pub fn published(&self, branch: &str) -> Option<String> {
        let (ok, said) = self.try_git(
            &self.origin,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        );
        ok.then_some(said)
    }
}

/// The Models each Provider double offers: one capable, its default, and one
/// cheap, which it runs its Errands on.
fn models(provider: &str) -> Vec<ModelDescriptor> {
    ["capable", "cheap"]
        .map(|id| ModelDescriptor {
            provider: ProviderId::new(provider),
            id: ModelId::new(format!("{provider}-{id}")),
            display_name: id.to_owned(),
            description: String::new(),
            is_default: id == "capable",
            availability: ModelAvailability::Available,
            options: Vec::new(),
            details: Default::default(),
        })
        .to_vec()
}

pub fn selection(provider: &str, model: &str) -> AgentSelection {
    AgentSelection {
        provider: ProviderId::new(provider),
        model: ModelId::new(format!("{provider}-{model}")),
        options: Vec::new(),
    }
}

/// A Server over a [`UserClone`], hosting Codex and Claude doubles, its Landing
/// on Codex.
pub struct Served {
    server: RunningServer,
    pub codex: ControlledProvider,
    pub claude: ControlledProvider,
    pub github: FakeGithub,
    _state: tempfile::TempDir,
    _config: tempfile::TempDir,
}

/// How a test's Server differs from any other's.
pub struct Setup {
    /// Its Config Document, beside the Providers it turns on.
    pub settings: Value,
    pub hook_timeout: Duration,
    pub hook_grace: Duration,
    pub errand_timeout: Duration,
    /// The most of a listing of changed files its Git is read for, where not
    /// as much as ever.
    pub listing_bytes: Option<usize>,
    /// How long its Git has to read anything, where not as long as ever.
    pub reads_within: Option<Duration>,
    /// How long a stop may take, and how long past that, where not as long as
    /// ever.
    pub shutdown: Option<(Duration, Duration)>,
    /// Why Codex cannot be used, where it cannot.
    pub codex: Option<ProviderUnavailability>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            // Nothing is derived of Shaman's own accord, so every Errand is
            // one the test asked for.
            settings: json!({ "derivation": { "errand": "off" } }),
            hook_timeout: PROGRESS_DEADLINE,
            hook_grace: Duration::from_millis(200),
            errand_timeout: PROGRESS_DEADLINE,
            listing_bytes: None,
            reads_within: None,
            shutdown: None,
            codex: None,
        }
    }
}

impl Served {
    pub async fn start(clone: &UserClone) -> Self {
        Self::with(clone, Setup::default()).await
    }

    pub async fn with(clone: &UserClone, setup: Setup) -> Self {
        let state = tempfile::tempdir().unwrap();
        let config_root = tempfile::tempdir().unwrap();
        let mut document = setup.settings;
        document["provider"] = json!({
            "codex": { "enabled": true },
            "claude": { "enabled": true },
        });
        std::fs::write(
            config_root.path().join("shaman.jsonc"),
            document.to_string(),
        )
        .unwrap();
        let config = ServerConfig::new(state.path(), "git-actions".to_owned())
            .unwrap()
            .with_config_dir(config_root.path());
        let github = FakeGithub::start(Flavor::DotCom).await;
        let mut timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            git_hook_timeout: setup.hook_timeout,
            git_hook_grace: setup.hook_grace,
            errand_timeout: setup.errand_timeout,
            ..ServerTimings::default()
        }
        .with_forge(access_to(
            &github,
            &[("GH_TOKEN", "ghp_gitactions0123456789")],
        ));
        if let Some((deadline, overrun)) = setup.shutdown {
            timings = timings.with_shutdown_deadline(deadline, overrun);
        }
        let double = |provider: &str| {
            let (runtime, double) =
                ControlledProvider::with_provider(ProviderId::new(provider), models(provider));
            runtime.declare_errand_selection(selection(provider, "cheap"));
            (runtime, double)
        };
        let (codex_runtime, codex) = double("codex");
        codex_runtime.set_unavailable(setup.codex);
        let (claude_runtime, claude) = double("claude");
        let mut source_control = GitSourceControl::default()
            .with_configuration_file(&clone.config)
            .with_shaman(env!("CARGO_BIN_EXE_shaman"));
        if let Some(bytes) = setup.listing_bytes {
            source_control = source_control.with_listing_bytes(bytes);
        }
        if let Some(reads_within) = setup.reads_within {
            source_control = source_control.with_timeout(reads_within);
        }
        let server = spawn_with_source_control(
            config,
            vec![codex_runtime, claude_runtime],
            timings,
            Arc::new(source_control),
        )
        .await
        .expect("spawn the Server");
        Self {
            server,
            codex,
            claude,
            github,
            _state: state,
            _config: config_root,
        }
    }

    pub fn descriptor(&self) -> &shaman::protocol::RuntimeDescriptor {
        self.server.descriptor()
    }

    pub async fn stop(self) {
        self.server.shutdown().await.expect("stop the Server");
    }

    /// Stops the Server where its stop outlasts its deadline, answering as it
    /// has stopped all the same.
    pub async fn stop_late(self) {
        self.server
            .shutdown()
            .await
            .expect_err("the stop outlasts its deadline");
    }

    pub async fn ask(&self, method: Method, path: &str, body: &Value) -> reqwest::Response {
        let descriptor = self.server.descriptor();
        loopback_client()
            .request(method, format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(body)
            .send()
            .await
            .expect("ask the Server")
    }

    /// What `POST path` answers.
    pub async fn answer<T: serde::de::DeserializeOwned>(&self, path: &str, body: Value) -> T {
        let response = self.ask(Method::POST, path, &body).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap()
    }

    /// Why `POST path` was refused.
    pub async fn refusal(&self, path: &str, body: Value) -> (StatusCode, GitActionError) {
        let response = self.ask(Method::POST, path, &body).await;
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(!status.is_success(), "{path}: {text}");
        let error: SessionError = serde_json::from_str(&text).unwrap();
        assert_eq!(error.code, SessionErrorCode::GitActionRefused, "{text}");
        let refused = *error.git_action.expect("it says what was refused");
        assert_eq!(refused.message, error.message);
        (status, refused)
    }

    pub async fn begin(&self, request: Value) -> GitActionId {
        self.answer::<StackedGitActionStarted>(GIT_STACKED_ACTIONS_PATH, request)
            .await
            .action_id
    }

    /// Follows `action`, past the event numbered `after` where it is given.
    pub async fn follow(&self, action: GitActionId, after: Option<u64>) -> Following {
        let path = git_stacked_action_events_path(action);
        let path = match after {
            Some(after) => format!("{path}?after_seq={after}"),
            None => path,
        };
        let response = self.ask(Method::GET, &path, &Value::Null).await;
        assert_eq!(response.status(), StatusCode::OK);
        let events = shaman_client::sse::Eventsource::eventsource(response.bytes_stream())
            .map(|event| event.expect("read the event stream"));
        Following::of(named_events(Box::pin(events), GIT_ACTION_EVENT))
    }

    /// Runs `request` to its end.
    pub async fn run(&self, request: Value) -> Ran {
        let action = self.begin(request).await;
        self.follow(action, None).await.through().await
    }

    pub async fn cancel(&self, action: GitActionId) {
        let response = self
            .ask(
                Method::POST,
                &git_stacked_action_cancel_path(action),
                &Value::Null,
            )
            .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    /// Begins a Session on Claude in `directory`, at work on its first Turn.
    pub async fn working_session(
        &mut self,
        directory: &Path,
        asked: &str,
    ) -> (SessionId, ControlledProviderSession) {
        let request = CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            preparation_id: None,
            agent_selection: Some(selection("claude", "capable")),
            execution_directory: ExecutionDirectory {
                path: directory.to_owned(),
            },
            prompt: InitialPrompt {
                id: PromptId::new(),
                text: asked.to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            session_id: None,
            approval_posture: None,
        };
        let snapshot: SessionSnapshot = self
            .answer("/v1/sessions", serde_json::to_value(request).unwrap())
            .await;
        let mut session = timeout(PROGRESS_DEADLINE, self.claude.next_start())
            .await
            .expect("the Session asks its Provider to start")
            .succeed(AgentIdentity {
                agent: AgentId::new("git-actions"),
                selection: selection("claude", "capable"),
            });
        timeout(PROGRESS_DEADLINE, session.next_turn())
            .await
            .expect("the first Turn begins")
            .succeed();
        (snapshot.session.id, session)
    }

    /// Begins a Session as [`Self::working_session`] does, its first Turn
    /// over.
    pub async fn idle_session(&mut self, directory: &Path, asked: &str) -> SessionId {
        let (id, session) = self.working_session(directory, asked).await;
        session.emit(ProviderEvent::TurnCompleted);
        self.session_where(id, |session| session.session.working_since.is_none())
            .await;
        id
    }

    pub async fn session_where(
        &self,
        id: SessionId,
        wanted: impl Fn(&SessionSnapshot) -> bool,
    ) -> SessionSnapshot {
        timeout(PROGRESS_DEADLINE, async {
            loop {
                let response = self
                    .ask(Method::GET, &format!("/v1/sessions/{id}"), &Value::Null)
                    .await;
                let snapshot: SessionSnapshot = response.json().await.unwrap();
                if wanted(&snapshot) {
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the Session comes to be as wanted")
    }
}

/// One follower of an action.
pub struct Following(
    std::pin::Pin<Box<dyn futures_util::Stream<Item = GitActionEvent> + Send + Unpin>>,
);

impl Following {
    pub fn of(
        events: impl futures_util::Stream<Item = GitActionEvent> + Send + Unpin + 'static,
    ) -> Self {
        Self(Box::pin(events))
    }

    pub async fn next(&mut self) -> Option<GitActionEvent> {
        timeout(PROGRESS_DEADLINE, self.0.next())
            .await
            .expect("the action says something more")
    }

    /// The events up to the first `wanted`, that one last.
    pub async fn until(
        &mut self,
        wanted: impl Fn(&GitActionEventKind) -> bool,
    ) -> Vec<GitActionEvent> {
        let mut heard = Vec::new();
        while let Some(event) = self.next().await {
            let found = wanted(&event.event);
            heard.push(event);
            if found {
                return heard;
            }
        }
        panic!("the action ended first: {heard:#?}");
    }

    /// Everything left to hear, to the stream's end.
    pub async fn through(mut self) -> Ran {
        let mut events = Vec::new();
        while let Some(event) = self.next().await {
            events.push(event);
        }
        let (outcome, finished) = match &events.last().expect("the action says something").event {
            GitActionEventKind::ActionFinished { outcome } => (outcome.clone(), true),
            GitActionEventKind::ActionFailed { outcome } => (outcome.clone(), false),
            last => panic!("the stream ended on {last:?}"),
        };
        assert_eq!(finished, outcome.error.is_none());
        Ran {
            outcome: *outcome,
            events,
        }
    }
}

/// An action that ended.
#[derive(Debug)]
pub struct Ran {
    pub outcome: GitActionOutcome,
    pub events: Vec<GitActionEvent>,
}

impl Ran {
    pub fn phases(&self) -> Vec<GitActionPhase> {
        self.events
            .iter()
            .filter_map(|event| match &event.event {
                GitActionEventKind::PhaseStarted { phase } => Some(*phase),
                _ => None,
            })
            .collect()
    }

    /// What its hooks wrote, a line each.
    pub fn output(&self) -> Vec<String> {
        output(&self.events)
    }

    #[track_caller]
    pub fn finished(self) -> GitActionOutcome {
        assert_eq!(self.outcome.error, None, "{:#?}", self.events);
        assert_eq!(self.outcome.failed_phase, None);
        self.outcome
    }

    #[track_caller]
    pub fn error(&self) -> &GitActionError {
        self.outcome.error.as_ref().expect("the action failed")
    }
}

pub fn output(events: &[GitActionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match &event.event {
            GitActionEventKind::HookOutput { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A pull request as GitHub's REST API answers opening one.
pub fn opened(number: u64, branch: &str, title: &str, draft: bool) -> Value {
    json!({
        "number": number,
        "html_url": format!("https://github.com/me/widget/pull/{number}"),
        "title": title,
        "body": "",
        "state": "open",
        "draft": draft,
        "head": {
            "ref": branch,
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
    })
}

/// Has `github` open pull request `number` where it is asked to, and answer
/// each read of one as [`reads_open`] does.
pub fn opens(github: &FakeGithub, number: u64) -> Arc<Mutex<Option<Value>>> {
    github.on(
        Method::POST,
        "/repos/me/widget/pulls",
        FakeResponse::status(201).with_json(opened(number, "feature/fix", "As opened", false)),
    );
    reads_open(github)
}

/// Has `github` answer each read of a branch's pull request with whatever it
/// was last told is open, at first none.
pub fn reads_open(github: &FakeGithub) -> Arc<Mutex<Option<Value>>> {
    let open: Arc<Mutex<Option<Value>>> = Arc::default();
    let read = open.clone();
    github.on_graphql_field("repository", move |field: &GraphqlField, variables| {
        let branch = variables
            .get(format!("{}_branch", field.key()))
            .and_then(Value::as_str);
        let node = read.lock().unwrap().clone();
        match branch {
            Some(_) => json!({ "pullRequests": { "nodes": node.into_iter().collect::<Vec<_>>() } }),
            None => json!({ "pullRequest": node }),
        }
    });
    open
}

/// A pull request open on `branch`, as GraphQL answers it.
pub fn open_on(number: u64, branch: &str) -> Value {
    json!({
        "number": number,
        "url": format!("https://github.com/me/widget/pull/{number}"),
        "title": "Open already",
        "body": "",
        "state": "OPEN",
        "isDraft": false,
        "headRefName": branch,
        "baseRefName": "main",
        "headRefOid": "abc",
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
