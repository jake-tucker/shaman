//! Prompts waiting behind a working Turn when a real `shaman __server` process
//! running a scripted Codex stops, each way a process can: killed outright,
//! killed at the moment of an admission, signalled, stopped by its reader, and
//! replaced (#804, ADR 0029). The cases themselves are the shared ones in
//! [`crate::support::queued_at_stop`].

use std::time::Duration;

use crate::codex_integration::{
    server_support::{detached_servers::DetachedServers, request_server_shutdown},
    support::ScriptedCodex,
};
use crate::support::{
    PROGRESS_DEADLINE,
    queued_at_stop::{AgentLog, Host, Reading, Stop, queued_prompts_do_not_outlive_their_server},
};
use diesel::{Connection, QueryableByName, RunQueryDsl, SqliteConnection, sql_types::BigInt};
use shaman::{
    protocol::{
        AdmitPromptRequest, CreateSessionRequest, InitialPrompt, PromptDelivery, PromptId,
        PromptStatus, RuntimeDescriptor, SessionSnapshot, ShutdownReason, TurnStatus,
    },
    server::ServerConfig,
};
use tokio::time::timeout;

/// A Codex that begins every Turn it is asked for, holds open the Turn of a
/// Prompt carrying the hold mark and completes every other at once, and
/// settles a Turn it is asked to interrupt. It never answers a steer, so a
/// Prompt steering the held Turn waits on it.
const CODEX: &str = r#"#!/bin/sh
printf '%s\n' "$$" > "$CODEX_FIXTURE_PID"
while IFS= read -r line; do
  append_line "$CODEX_FIXTURE_LOG" "$line"
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9]*\),.*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{}}\n' "$id"
      ;;
    *'"method":"config/read"'*)
      printf '{"id":%s,"result":{"config":{},"origins":{}}}\n' "$id"
      ;;
    *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
      printf '{"id":%s,"result":{"thread":{"id":"native-thread"},"model":"gpt-fixture"}}\n' "$id"
      ;;
    *'"method":"turn/start"'*)
      turn=1
      if [ -e "$CODEX_FIXTURE_ATTEMPTS" ]; then
        turn=$(( $(cat "$CODEX_FIXTURE_ATTEMPTS") + 1 ))
      fi
      printf '%s\n' "$turn" > "$CODEX_FIXTURE_ATTEMPTS"
      printf '{"id":%s,"result":{"turn":{"id":"native-turn-%s"}}}\n' "$id" "$turn"
      printf '{"method":"item/started","params":{"threadId":"native-thread","turnId":"native-turn-%s","item":{"type":"agentMessage","id":"message-%s","text":""}}}\n' "$turn" "$turn"
      case "$line" in
        *HOLD-THIS-TURN*)
          printf ready > "$CODEX_FIXTURE_READY"
          ;;
        *)
          printf '{"method":"item/completed","params":{"threadId":"native-thread","turnId":"native-turn-%s","item":{"type":"agentMessage","id":"message-%s","text":"Answer %s."}}}\n' "$turn" "$turn" "$turn"
          printf '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"native-turn-%s","status":"completed","items":[]}}}\n' "$turn"
          ;;
      esac
      ;;
    *'"method":"turn/interrupt"'*)
      turn=$(cat "$CODEX_FIXTURE_ATTEMPTS")
      printf '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"native-turn-%s","status":"interrupted","items":[]}}}\n' "$turn"
      printf '{"id":%s,"result":{}}\n' "$id"
      ;;
  esac
done
"#;

/// The state, data and Workspace directories `shaman __server` processes run
/// on, one after another, with the process running now.
struct ProcessHost<'a> {
    codex: &'a ScriptedCodex,
    state: DetachedServers,
    data: tempfile::TempDir,
    workspace: tempfile::TempDir,
    channel: String,
    running: Option<(std::process::Child, RuntimeDescriptor)>,
    last: Option<RuntimeDescriptor>,
}

impl<'a> ProcessHost<'a> {
    fn new(codex: &'a ScriptedCodex, channel: &str) -> Self {
        Self {
            codex,
            state: DetachedServers::new(),
            data: tempfile::tempdir().expect("create isolated data root"),
            workspace: tempfile::tempdir().expect("create valid Workspace"),
            channel: channel.to_owned(),
            running: None,
            last: None,
        }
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
            .env("SHAMAN_CODEX_PATH", self.codex.executable())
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
            Stop::Shutdown => unreachable!("a process is stopped from outside it"),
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

async fn case(channel: &str, stop: Stop, reading: Reading) {
    let codex = ScriptedCodex::new(CODEX);
    let mut host = ProcessHost::new(&codex, channel);
    let workspace = host.workspace.path().to_owned();
    queued_prompts_do_not_outlive_their_server(
        &mut host,
        &AgentLog(codex.log()),
        &workspace,
        stop,
        reading,
    )
    .await;
}

#[tokio::test]
async fn a_crash_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("queued-at-crash", Stop::Crash, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_crash_at_admission_leaves_no_prompt_waiting_whatever_storage_took() {
    case(
        "queued-at-crash-at-admission",
        Stop::CrashAtAdmission,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_signal_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("queued-at-signal", Stop::Signal, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_manual_stop_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("queued-at-manual-stop", Stop::Manual, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_replacement_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("queued-at-replacement", Stop::Replacement, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_session_left_unread_through_a_server_is_withdrawn_from_as_it_is_first_read() {
    case("queued-left-unread", Stop::Crash, Reading::LeftUnread).await;
}

/// The control the probe kept: a Prompt steering the held Turn, which Codex
/// never answers, is withdrawn too, after a crash and after a replacement,
/// as it was before.
#[tokio::test]
async fn a_prompt_steering_the_working_turn_is_withdrawn_at_a_crash_and_a_replacement() {
    for (channel, stop) in [
        ("steering-at-crash", Stop::Crash),
        ("steering-at-replacement", Stop::Replacement),
    ] {
        let codex = ScriptedCodex::new(CODEX);
        let mut host = ProcessHost::new(&codex, channel);
        let first = host.start().await;
        let request = |path: &str| {
            crate::support::loopback_client()
                .post(format!("{}{path}", first.base_url))
                .bearer_auth(&first.token)
                .timeout(PROGRESS_DEADLINE)
        };
        let created = request("/v1/sessions")
            .json(&CreateSessionRequest {
                session_id: None,
                preparation_id: None,
                agent_selection: None,
                execution_directory: shaman::protocol::ExecutionDirectory {
                    path: host.workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "A the Prompt whose Turn works HOLD-THIS-TURN".to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
            })
            .send()
            .await
            .expect("request a Session")
            .error_for_status()
            .expect("create the Session")
            .json::<SessionSnapshot>()
            .await
            .expect("decode the created Session");
        codex.wait_until_ready().await;
        let steer = PromptId::new();
        let session_id = created.session.id;
        request(&format!("/v1/sessions/{session_id}/prompts"))
            .json(&AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: steer,
                    text: "S steering the working Turn".to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Steer,
            })
            .send()
            .await
            .expect("send the steer")
            .error_for_status()
            .expect("the steer is admitted");

        host.stop(stop, &[steer]).await;
        let next = host.start().await;
        let restored = crate::support::loopback_client()
            .get(format!("{}/v1/sessions/{session_id}", next.base_url))
            .bearer_auth(&next.token)
            .timeout(PROGRESS_DEADLINE)
            .send()
            .await
            .expect("read the Session")
            .json::<SessionSnapshot>()
            .await
            .expect("decode the Session");
        let read = restored
            .prompts
            .iter()
            .find(|prompt| prompt.id == steer)
            .expect("storage held the steer");
        assert_eq!(read.status, PromptStatus::Cancelled, "{stop:?}");
        assert_eq!(read.withdrawal, None);
        assert!(
            restored
                .turns
                .iter()
                .all(|turn| turn.status == TurnStatus::Failed)
        );
        host.stop(Stop::Manual, &[]).await;
    }
}
