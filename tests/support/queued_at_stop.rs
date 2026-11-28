//! The cases ticket #804 ran against a real Server to see what becomes of
//! Prompts waiting behind a working Turn when their Server stops — "the
//! probe" below — as assertions any Provider's suite runs against its own
//! scripted Agent. A Session's first Turn is held working, Prompts wait
//! behind it, the Server is stopped one way, and the next Server must hold
//! none waiting on its idle Session, nor deliver one however the reader goes
//! on: by a cancel, a promotion, an interrupt, or a Prompt of their own sent
//! or queued. The probe's control, a Prompt steering the held Turn that the
//! Agent never answers, is withdrawn the same way.
//!
//! A suite supplies a [`Host`], which starts and stops the Server — a real
//! `shaman __server` process, [`process::ProcessHost`], on Unix — and an
//! Agent scripted, through [`marked`], to hold open the Turn of any Prompt
//! carrying [`HOLD`], to leave unanswered a steer carrying [`UNANSWERED`],
//! and to complete every other Turn at once, writing everything it was sent
//! to a log the case reads.

use std::{future::Future, path::Path, time::Duration};

use shaman::protocol::{
    AdmitPromptRequest, CreateSessionRequest, InitialPrompt, PromptDelivery, PromptId,
    PromptStatus, RuntimeDescriptor, SessionId, SessionListItem, SessionSnapshot, SessionStatus,
    TurnStatus,
};
use tokio::time::timeout;

use crate::support::{
    PROGRESS_DEADLINE,
    attachments::{bound, png, uploaded},
};

/// What a scripted Agent finds in a Prompt whose Turn it holds open.
pub const HOLD: &str = "HOLD-THIS-TURN";

/// What a scripted Agent finds in a steer it never answers.
pub const UNANSWERED: &str = "STEER-UNANSWERED";

/// `script` with the marks the Agent looks for written in place of
/// `__HOLD__` and `__UNANSWERED__`.
pub fn marked(script: &str) -> String {
    script
        .replace("__HOLD__", HOLD)
        .replace("__UNANSWERED__", UNANSWERED)
}

/// The Prompts queued behind the working Turn, the second carrying a picture.
const QUEUED: [&str; 2] = ["B1 queued first behind it", "B2 queued next behind it"];
/// The label the second queued Prompt binds its picture to.
const PICTURE: &str = "[Image 1]";
/// What the reader sends once the next Server serves.
const SENT_AFTER: &str = "C sent after the stop";
/// What the reader queues after that.
const QUEUED_AFTER: &str = "D queued after the stop";

/// How long a case watches for a Server doing something by itself that it
/// must not: begin a Turn for a withdrawn Prompt. Waiting longer would only
/// prove the same thing more slowly; a Server that delivered a queued Prompt
/// did so as the Turn ahead settled.
const QUIET: Duration = Duration::from_millis(250);

/// How a Server is stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    /// Killed outright once storage holds the Prompts waiting.
    Crash,
    /// Killed outright as soon as the last Prompt's admission has answered,
    /// before storage may have taken it.
    CrashAtAdmission,
    /// Asked to stop by a signal.
    Signal,
    /// Stopped by its reader.
    Manual,
    /// Stopped to make way for another.
    Replacement,
}

/// Starts and stops the Server a case runs against, on the same state each
/// time, and reads what that state holds of a Prompt.
pub trait Host {
    /// Starts a Server and answers once it serves.
    fn start(&mut self) -> impl Future<Output = RuntimeDescriptor>;
    /// Whether the scripted Agent answers a discovery of its Models, which a
    /// Session begun with no Agent Selection then waits on.
    fn discovers_models(&self) -> bool;
    /// Stops the Server started last as `stop` says, and answers once it has
    /// gone. `waiting` are the Prompts a crash must find stored first.
    fn stop(&mut self, stop: Stop, waiting: &[PromptId]) -> impl Future<Output = ()>;
    /// How storage holds `prompt` while no Server runs, where it holds it.
    fn stored_status(&self, prompt: PromptId) -> Option<PromptStatus>;
}

/// Whether the Agent whose log is `agent_log` was ever sent `text`.
fn sent(agent_log: &Path, text: &str) -> bool {
    std::fs::read_to_string(agent_log).is_ok_and(|log| log.contains(text))
}

/// Whether the Session is read in the first Server after the stop, or only
/// after a Server that never read it has come and gone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reading {
    AtOnce,
    /// The Session is left unread through one whole Server, which only lists
    /// it, so it is withdrawn from as it is first read.
    LeftUnread,
}

/// Starts a Server and begins a Session on it whose first Turn the Agent
/// holds open, answering once that Turn works.
async fn working_session(host: &mut impl Host, workspace: &Path) -> (RuntimeDescriptor, SessionId) {
    let first = host.start().await;
    if host.discovers_models() {
        wait_for_a_model(&first).await;
    }
    let created = request(&first, reqwest::Method::POST, "/v1/sessions")
        .json(&CreateSessionRequest {
            session_id: None,
            preparation_id: None,
            agent_selection: None,
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.to_owned(),
            },
            prompt: prompt(&format!("A the Prompt whose Turn works {HOLD}")),
        })
        .send()
        .await
        .expect("request a Session")
        .error_for_status()
        .expect("create the Session")
        .json::<SessionSnapshot>()
        .await
        .expect("decode the created Session");
    let session_id = created.session.id;
    read_until(&first, session_id, "the first Turn works", |snapshot| {
        snapshot
            .turns
            .iter()
            .any(|turn| turn.status == TurnStatus::Active)
    })
    .await;
    (first, session_id)
}

/// Asserts what the next Server read, `restored`, after `stop`: idle, nothing
/// waiting, and each of `withdrawn` cancelled with no reason named, or, only
/// after a crash at admission, not held at all.
fn assert_withdrawn(restored: &SessionSnapshot, withdrawn: &[PromptId], stop: Stop) {
    assert_eq!(restored.session.status, SessionStatus::Idle, "{stop:?}");
    assert_eq!(restored.session.working_since, None, "{stop:?}");
    assert!(
        !restored
            .prompts
            .iter()
            .any(|prompt| prompt.status == PromptStatus::Pending),
        "after {stop:?} no Prompt waits on the idle Session: {:?}",
        restored.prompts
    );
    for id in withdrawn {
        match restored.prompts.iter().find(|prompt| prompt.id == *id) {
            Some(prompt) => {
                assert_eq!(
                    prompt.status,
                    PromptStatus::Cancelled,
                    "{} after {stop:?}",
                    prompt.text
                );
                assert_eq!(
                    prompt.withdrawal, None,
                    "{} is withdrawn naming no reason",
                    prompt.text
                );
            }
            // Only a crash at admission may leave storage without it.
            None => assert_eq!(
                stop,
                Stop::CrashAtAdmission,
                "a Prompt is lost after {stop:?}"
            ),
        }
    }
    if stop != Stop::CrashAtAdmission {
        assert!(
            restored
                .turns
                .iter()
                .all(|turn| turn.status == TurnStatus::Failed),
            "the Turn the Prompts waited behind failed: {:?}",
            restored.turns
        );
    }
}

/// Runs every case of the probe against one stop: the next Server holds no
/// Prompt waiting on the idle Session and never delivers one withdrawn,
/// whatever the reader does next.
pub async fn queued_prompts_do_not_outlive_their_server(
    host: &mut impl Host,
    agent_log: &Path,
    workspace: &Path,
    stop: Stop,
    reading: Reading,
) {
    let (first, session_id) = working_session(host, workspace).await;
    let picture = uploaded(&first, png(2, 2)).await;
    let mut queued = Vec::new();
    for (index, text) in QUEUED.into_iter().enumerate() {
        let mut queuing = prompt(text);
        if index == 1 {
            queuing.text = format!("{text} {PICTURE}");
            queuing.attachments = vec![bound(&picture, &queuing.text, PICTURE)];
        }
        queued.push(queuing.clone());
        assert_eq!(
            admit(&first, session_id, queuing, PromptDelivery::Queue).await,
            reqwest::StatusCode::CREATED,
            "queue {text}"
        );
    }
    let queued_ids = queued.iter().map(|prompt| prompt.id).collect::<Vec<_>>();

    host.stop(stop, &queued_ids).await;
    let mut next = host.start().await;
    if reading == Reading::LeftUnread {
        let listed = list(&next).await;
        let summary = listed
            .iter()
            .find_map(|item| item.readable().filter(|s| s.session.id == session_id))
            .expect("the unread Session is listed");
        assert_eq!(
            summary.session.working_since, None,
            "a listing never reports work no process is doing"
        );
        host.stop(Stop::Manual, &[]).await;
        for id in &queued_ids {
            assert_eq!(
                host.stored_status(*id),
                Some(PromptStatus::Pending),
                "a Server that never read the Session left its Prompts as they were"
            );
        }
        next = host.start().await;
    }

    let restored = read(&next, session_id).await;
    assert_withdrawn(&restored, &queued_ids, stop);
    if let Some(with_picture) = restored
        .prompts
        .iter()
        .find(|prompt| prompt.id == queued_ids[1])
    {
        assert_eq!(
            with_picture.attachments, queued[1].attachments,
            "the withdrawn Prompt keeps the picture it binds"
        );
    }
    let turns_after_the_stop = restored.turns.len();
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        read(&next, session_id).await.turns.len(),
        turns_after_the_stop,
        "the Server begins no Turn by itself"
    );

    // Each act a reader might take on what the probe found still waiting: a
    // cancel finds it cancelled already, and a promotion ("Steer now") is
    // refused rather than leaving it waiting as a steer to be lost.
    let [cancelled, promoted] = [queued_ids[0], queued_ids[1]];
    if restored.prompts.iter().any(|prompt| prompt.id == cancelled) {
        let cancel = request(
            &next,
            reqwest::Method::POST,
            &format!("/v1/sessions/{session_id}/prompts/{cancelled}/cancel"),
        )
        .send()
        .await
        .expect("cancel a withdrawn Prompt");
        assert!(
            cancel.status().is_success(),
            "a withdrawn Prompt cancels as one cancelled already: {}",
            cancel.status()
        );
    }
    let promote = request(
        &next,
        reqwest::Method::POST,
        &format!("/v1/sessions/{session_id}/prompts/{promoted}/promote"),
    )
    .send()
    .await
    .expect("promote a withdrawn Prompt");
    assert!(
        promote.status().is_client_error(),
        "a withdrawn Prompt is not promoted: {}",
        promote.status()
    );
    let unmoved = read(&next, session_id).await;
    assert!(
        !unmoved
            .prompts
            .iter()
            .any(|prompt| prompt.status == PromptStatus::Pending),
        "neither leaves a Prompt waiting: {:?}",
        unmoved.prompts
    );
    let interrupted = request(
        &next,
        reqwest::Method::POST,
        &format!("/v1/sessions/{session_id}/interrupt"),
    )
    .send()
    .await
    .expect("interrupt the idle Session");
    assert_eq!(
        interrupted.status(),
        reqwest::StatusCode::CONFLICT,
        "nothing waits to be interrupted"
    );

    // The reader's own Prompts begin Turns, and nothing withdrawn follows
    // either of them.
    for (text, delivery) in [
        (SENT_AFTER, PromptDelivery::Steer),
        (QUEUED_AFTER, PromptDelivery::Queue),
    ] {
        let sending = prompt(text);
        let sent_id = sending.id;
        assert_eq!(
            admit(&next, session_id, sending, delivery).await,
            reqwest::StatusCode::CREATED,
            "send {text}"
        );
        read_until(
            &next,
            session_id,
            "the Prompt sent after the stop is delivered and its Turn settles",
            |snapshot| {
                snapshot.turns.iter().any(|turn| {
                    turn.prompt_id == Some(sent_id) && turn.status == TurnStatus::Completed
                }) && snapshot.session.working_since.is_none()
            },
        )
        .await;
    }
    tokio::time::sleep(QUIET).await;
    let after = read(&next, session_id).await;
    assert_eq!(
        after.turns.len(),
        turns_after_the_stop + 2,
        "only the reader's own Prompts began Turns: {:?}",
        after.turns
    );
    for (id, text) in queued_ids.iter().zip(QUEUED) {
        assert!(
            !sent(agent_log, text),
            "the Agent is never sent {text}, written before the stop"
        );
        if let Some(prompt) = after.prompts.iter().find(|prompt| prompt.id == *id) {
            assert_eq!(
                prompt.status,
                PromptStatus::Cancelled,
                "{text} stays withdrawn"
            );
        }
    }
    assert!(
        !after
            .messages
            .iter()
            .any(|message| QUEUED.iter().any(|text| message.content.starts_with(text))),
        "no withdrawn Prompt stands in the Transcript"
    );
    host.stop(Stop::Manual, &[]).await;
}

/// The probe's control: a Prompt steering the held Turn, sent to the Agent
/// and never answered, is withdrawn after `stop` as a queued one is.
pub async fn a_steer_waiting_on_the_working_turn_is_withdrawn(
    host: &mut impl Host,
    agent_log: &Path,
    workspace: &Path,
    stop: Stop,
) {
    let (first, session_id) = working_session(host, workspace).await;
    let steer = prompt(&format!("S steering the working Turn {UNANSWERED}"));
    let steer_id = steer.id;
    assert_eq!(
        admit(&first, session_id, steer, PromptDelivery::Steer).await,
        reqwest::StatusCode::CREATED,
        "send the steer"
    );
    timeout(PROGRESS_DEADLINE, async {
        while !sent(agent_log, UNANSWERED) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the Agent is sent the steer");
    let steering = read(&first, session_id).await;
    assert_eq!(
        steering
            .prompts
            .iter()
            .find(|prompt| prompt.id == steer_id)
            .map(|prompt| prompt.status),
        Some(PromptStatus::Pending),
        "the steer waits on the Agent that never answers it"
    );

    host.stop(stop, &[steer_id]).await;
    let next = host.start().await;
    assert_withdrawn(&read(&next, session_id).await, &[steer_id], stop);
    host.stop(Stop::Manual, &[]).await;
}

fn prompt(text: &str) -> InitialPrompt {
    InitialPrompt {
        id: PromptId::new(),
        text: text.to_owned(),
        skill_invocations: Vec::new(),
        attachments: Vec::new(),
    }
}

fn request(
    descriptor: &RuntimeDescriptor,
    method: reqwest::Method,
    path: &str,
) -> reqwest::RequestBuilder {
    crate::support::loopback_client()
        .request(method, format!("{}{path}", descriptor.base_url))
        .bearer_auth(&descriptor.token)
        .timeout(PROGRESS_DEADLINE)
}

async fn admit(
    descriptor: &RuntimeDescriptor,
    session_id: SessionId,
    prompt: InitialPrompt,
    delivery: PromptDelivery,
) -> reqwest::StatusCode {
    request(
        descriptor,
        reqwest::Method::POST,
        &format!("/v1/sessions/{session_id}/prompts"),
    )
    .json(&AdmitPromptRequest { prompt, delivery })
    .send()
    .await
    .expect("admit a Prompt")
    .status()
}

async fn read(descriptor: &RuntimeDescriptor, session_id: SessionId) -> SessionSnapshot {
    request(
        descriptor,
        reqwest::Method::GET,
        &format!("/v1/sessions/{session_id}"),
    )
    .send()
    .await
    .expect("read the Session")
    .error_for_status()
    .expect("the Session reads")
    .json()
    .await
    .expect("decode the Session")
}

async fn list(descriptor: &RuntimeDescriptor) -> Vec<SessionListItem> {
    request(descriptor, reqwest::Method::GET, "/v1/sessions")
        .send()
        .await
        .expect("list Sessions")
        .error_for_status()
        .expect("the listing answers")
        .json()
        .await
        .expect("decode the listing")
}

/// Waits until the Server's Model Catalog offers a Model, which a Session
/// begun with no Agent Selection takes its default from.
async fn wait_for_a_model(descriptor: &RuntimeDescriptor) {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let catalog = request(descriptor, reqwest::Method::GET, "/v1/models")
                .send()
                .await
                .expect("read the Model Catalog")
                .json::<shaman::protocol::ModelCatalog>()
                .await
                .expect("decode the Model Catalog");
            if catalog
                .providers
                .iter()
                .any(|provider| !provider.models.is_empty())
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the scripted Agent's Models are discovered");
}

async fn read_until(
    descriptor: &RuntimeDescriptor,
    session_id: SessionId,
    what: &str,
    predicate: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            let snapshot = read(descriptor, session_id).await;
            if predicate(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"))
}

/// The [`Host`] that runs real `shaman __server` processes.
#[cfg(unix)]
pub mod process {
    use std::{path::Path, time::Duration};

    use diesel::{Connection, QueryableByName, RunQueryDsl, SqliteConnection, sql_types::Text};
    use shaman::{
        protocol::{PromptId, PromptStatus, RuntimeDescriptor, ShutdownReason},
        server::ServerConfig,
    };
    use tokio::time::timeout;

    use super::{Host, Stop};
    use crate::support::{
        PROGRESS_DEADLINE, detached_servers::DetachedServers, request_server_shutdown,
    };

    /// The state, data and Workspace directories `shaman __server` processes run
    /// on, one after another, with the process running now, the scripted Agent
    /// standing in for one Provider and the others pointed at nothing.
    pub struct ProcessHost<'a> {
        path_variable: &'static str,
        discovers_models: bool,
        agent: &'a Path,
        state: DetachedServers,
        data: tempfile::TempDir,
        pub workspace: tempfile::TempDir,
        channel: String,
        running: Option<(std::process::Child, RuntimeDescriptor)>,
        last: Option<RuntimeDescriptor>,
    }

    impl<'a> ProcessHost<'a> {
        /// A host running the scripted Agent at `agent` as the Provider whose
        /// program `path_variable` names, on `channel`.
        pub fn new(path_variable: &'static str, agent: &'a Path, channel: &str) -> Self {
            Self {
                path_variable,
                discovers_models: true,
                agent,
                state: DetachedServers::new(),
                data: tempfile::tempdir().expect("create isolated data root"),
                workspace: tempfile::tempdir().expect("create valid Workspace"),
                channel: channel.to_owned(),
                running: None,
                last: None,
            }
        }

        /// The same host for an Agent that answers no discovery of its
        /// Models, whose Sessions begin without waiting on one.
        pub fn discovering_no_models(mut self) -> Self {
            self.discovers_models = false;
            self
        }

        fn config(&self) -> ServerConfig {
            ServerConfig::new(self.state.state_dir(), &self.channel)
                .expect("configure isolated server")
                .with_data_dir(self.data.path())
        }

        /// How storage holds `prompt`, where it holds it.
        fn stored(&self, prompt: PromptId) -> Option<PromptStatus> {
            #[derive(QueryableByName)]
            struct Payload {
                #[diesel(sql_type = Text)]
                payload: String,
            }
            let path = self.config().data_dir().join("shaman.db");
            let mut connection =
                SqliteConnection::establish(path.to_str().expect("the database path is UTF-8"))
                    .ok()?;
            let stored =
                diesel::sql_query(format!("SELECT payload FROM prompts WHERE id = '{prompt}'"))
                    .get_result::<Payload>(&mut connection)
                    .ok()?;
            let payload = serde_json::from_str::<serde_json::Value>(&stored.payload)
                .expect("a stored Prompt's payload is JSON");
            Some(
                serde_json::from_value(payload["status"].clone())
                    .expect("a stored Prompt names its status"),
            )
        }

        async fn exited(&mut self) {
            let (mut process, descriptor) = self.running.take().expect("a Server runs");
            timeout(PROGRESS_DEADLINE, async {
                while process
                    .try_wait()
                    .expect("poll the server process")
                    .is_none()
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the server process exits");
            self.last = Some(descriptor);
        }
    }

    impl Host for ProcessHost<'_> {
        fn discovers_models(&self) -> bool {
            self.discovers_models
        }

        fn stored_status(&self, prompt: PromptId) -> Option<PromptStatus> {
            self.stored(prompt)
        }

        async fn start(&mut self) -> RuntimeDescriptor {
            let config = self.config();
            config
                .create_private_runtime_dir()
                .expect("make the server's directories");
            let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_shaman"));
            command
                .arg("__server")
                .arg("--state-dir")
                .arg(self.state.state_dir())
                .arg("--data-dir")
                .arg(self.data.path())
                .arg("--channel")
                .arg(&self.channel)
                .envs(self.state.isolated_environment())
                .env(self.path_variable, self.agent)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let process = command.spawn().expect("spawn isolated server process");
            let previous = self.last.as_ref().map(|last| last.instance_id);
            let descriptor = timeout(PROGRESS_DEADLINE, async {
                loop {
                    if let Some(descriptor) = std::fs::File::open(config.descriptor_path())
                        .ok()
                        .and_then(|file| serde_json::from_reader::<_, RuntimeDescriptor>(file).ok())
                        .filter(|found| previous != Some(found.instance_id))
                        && crate::support::loopback_client()
                            .get(format!("{}/v1/sessions", descriptor.base_url))
                            .bearer_auth(&descriptor.token)
                            .timeout(Duration::from_millis(500))
                            .send()
                            .await
                            .is_ok_and(|response| response.status().is_success())
                    {
                        return descriptor;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the server process publishes its descriptor and serves");
            self.running = Some((process, descriptor.clone()));
            descriptor
        }

        async fn stop(&mut self, stop: Stop, waiting: &[PromptId]) {
            if stop == Stop::Crash {
                timeout(PROGRESS_DEADLINE, async {
                    while !waiting.iter().all(|prompt| self.stored(*prompt).is_some()) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("storage takes the Prompts waiting");
            }
            let (process, descriptor) = self.running.as_mut().expect("a Server runs");
            match stop {
                Stop::Crash | Stop::CrashAtAdmission => {
                    process.kill().expect("kill the server process");
                }
                Stop::Signal => {
                    let pid = libc::pid_t::try_from(process.id()).expect("server PID fits a pid_t");
                    assert_eq!(
                        unsafe { libc::kill(pid, libc::SIGTERM) },
                        0,
                        "signal the server process"
                    );
                }
                Stop::Manual | Stop::Replacement => {
                    let reason = if stop == Stop::Manual {
                        ShutdownReason::Manual
                    } else {
                        ShutdownReason::Replacement
                    };
                    let response = request_server_shutdown(descriptor, reason).await;
                    assert!(response.status().is_success(), "{}", response.status());
                }
            }
            self.exited().await;
        }
    }

    impl Drop for ProcessHost<'_> {
        fn drop(&mut self) {
            if let Some((mut process, _)) = self.running.take()
                && matches!(process.try_wait(), Ok(None))
            {
                let _ = process.kill();
                let _ = process.wait();
            }
        }
    }
}
