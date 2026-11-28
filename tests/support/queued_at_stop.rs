//! The cases of what becomes of Prompts waiting behind a working Turn when
//! their Server stops (#804), as assertions any Provider's suite runs against
//! its own scripted Agent: a Session's first Turn is held working, two Prompts
//! are queued behind it, the Server is stopped one way, and the next Server
//! must hold neither waiting on its idle Session, nor deliver either however
//! the reader goes on — by a cancel, a promotion, an interrupt, or a Prompt of
//! their own sent or queued.
//!
//! A suite supplies a [`Host`], which starts and stops the Server — a real
//! `shaman __server` process, [`process::ProcessHost`], on Unix — and an
//! Agent scripted to hold open the Turn of any Prompt carrying [`HOLD`] and to
//! complete every other Turn at once, writing everything it was sent to a log
//! the case reads.

use std::{future::Future, path::Path, time::Duration};

use shaman::protocol::{
    AdmitPromptRequest, CreateSessionRequest, InitialPrompt, PromptDelivery, PromptId,
    PromptStatus, RuntimeDescriptor, SessionId, SessionListItem, SessionSnapshot, SessionStatus,
    TurnStatus,
};
use tokio::time::timeout;

use crate::support::PROGRESS_DEADLINE;

/// What a scripted Agent finds in a Prompt whose Turn it holds open.
pub const HOLD: &str = "HOLD-THIS-TURN";

/// The Prompt whose Turn is working when the Server stops.
const FIRST: &str = "A the Prompt whose Turn works HOLD-THIS-TURN";
/// The Prompts queued behind it.
const QUEUED: [&str; 2] = ["B1 queued first behind it", "B2 queued next behind it"];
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
    /// Killed outright once storage holds the Prompts queued.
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
/// time.
pub trait Host {
    /// Starts a Server and answers once it serves.
    fn start(&mut self) -> impl Future<Output = RuntimeDescriptor>;
    /// Whether the scripted Agent answers a discovery of its Models, which a
    /// Session begun with no Agent Selection then waits on.
    fn discovers_models(&self) -> bool;
    /// Stops the Server started last as `stop` says, and answers once it has
    /// gone. `queued` are the Prompts a crash must find stored first.
    fn stop(&mut self, stop: Stop, queued: &[PromptId]) -> impl Future<Output = ()>;
}

/// What a scripted Agent was sent, read from the log it writes.
pub struct AgentLog<'a>(pub &'a Path);

impl AgentLog<'_> {
    /// Whether the Agent was ever sent `text`.
    pub fn was_sent(&self, text: &str) -> bool {
        std::fs::read_to_string(self.0).is_ok_and(|log| log.contains(text))
    }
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

/// Runs every case of the probe against one stop: the next Server holds no
/// Prompt waiting on the idle Session and never delivers one withdrawn,
/// whatever the reader does next.
pub async fn queued_prompts_do_not_outlive_their_server(
    host: &mut impl Host,
    agent: &AgentLog<'_>,
    workspace: &Path,
    stop: Stop,
    reading: Reading,
) {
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
            prompt: prompt(FIRST),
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
    let mut queued = Vec::new();
    for text in QUEUED {
        let answer = admit(&first, session_id, text, PromptDelivery::Queue).await;
        assert_eq!(answer.0, reqwest::StatusCode::CREATED, "queue {text}");
        queued.push(answer.1);
    }

    host.stop(stop, &queued).await;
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
        next = host.start().await;
    }

    let restored = read(&next, session_id).await;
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
    for (id, text) in queued.iter().zip(QUEUED) {
        match restored.prompts.iter().find(|prompt| prompt.id == *id) {
            Some(prompt) => {
                assert_eq!(
                    prompt.status,
                    PromptStatus::Cancelled,
                    "{text} after {stop:?}"
                );
                assert_eq!(
                    prompt.withdrawal, None,
                    "{text} is withdrawn naming no reason"
                );
            }
            // Only a crash at admission may leave storage without it.
            None => assert_eq!(
                stop,
                Stop::CrashAtAdmission,
                "{text} is lost after {stop:?}"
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
    let [cancelled, promoted] = [queued[0], queued[1]];
    let cancel = request(
        &next,
        reqwest::Method::POST,
        &format!("/v1/sessions/{session_id}/prompts/{cancelled}/cancel"),
    )
    .send()
    .await
    .expect("cancel a withdrawn Prompt");
    assert!(
        cancel.status().is_success() || cancel.status().is_client_error(),
        "cancelling a withdrawn Prompt: {}",
        cancel.status()
    );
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
        let (status, sent) = admit(&next, session_id, text, delivery).await;
        assert_eq!(status, reqwest::StatusCode::CREATED, "send {text}");
        read_until(
            &next,
            session_id,
            "the Prompt sent after the stop is delivered and its Turn settles",
            |snapshot| {
                snapshot.turns.iter().any(|turn| {
                    turn.prompt_id == Some(sent) && turn.status == TurnStatus::Completed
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
    for (id, text) in queued.iter().zip(QUEUED) {
        assert!(
            !agent.was_sent(text),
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
            .any(|message| QUEUED.contains(&message.content.as_str())),
        "no withdrawn Prompt stands in the Transcript"
    );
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
    text: &str,
    delivery: PromptDelivery,
) -> (reqwest::StatusCode, PromptId) {
    let prompt = prompt(text);
    let id = prompt.id;
    let response = request(
        descriptor,
        reqwest::Method::POST,
        &format!("/v1/sessions/{session_id}/prompts"),
    )
    .json(&AdmitPromptRequest { prompt, delivery })
    .send()
    .await
    .expect("admit a Prompt");
    (response.status(), id)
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

    use diesel::{Connection, QueryableByName, RunQueryDsl, SqliteConnection, sql_types::BigInt};
    use shaman::{
        protocol::{PromptId, RuntimeDescriptor, ShutdownReason},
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

        /// Whether storage holds `prompt`, which a crash would otherwise take
        /// with it.
        fn stored(&self, prompt: PromptId) -> bool {
            #[derive(QueryableByName)]
            struct Count {
                #[diesel(sql_type = BigInt)]
                count: i64,
            }
            let path = self.config().data_dir().join("shaman.db");
            let Ok(mut connection) =
                SqliteConnection::establish(path.to_str().expect("the database path is UTF-8"))
            else {
                return false;
            };
            diesel::sql_query(format!(
                "SELECT count(*) AS count FROM prompts WHERE id = '{prompt}'"
            ))
            .get_result::<Count>(&mut connection)
            .is_ok_and(|found| found.count == 1)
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

        async fn stop(&mut self, stop: Stop, queued: &[PromptId]) {
            if stop == Stop::Crash {
                timeout(PROGRESS_DEADLINE, async {
                    while !queued.iter().all(|prompt| self.stored(*prompt)) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("storage takes the queued Prompts");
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
