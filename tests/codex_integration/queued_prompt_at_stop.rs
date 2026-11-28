//! Prompts waiting behind a working Turn when a real `shaman __server` process
//! running a scripted Codex stops, each way a process can: killed outright,
//! killed at the moment of an admission, signalled, stopped by its reader, and
//! replaced (#804, ADR 0029). The cases themselves are the shared ones in
//! [`crate::support::queued_at_stop`].

use crate::codex_integration::support::ScriptedCodex;
use crate::support::{
    PROGRESS_DEADLINE,
    queued_at_stop::{
        AgentLog, Host, Reading, Stop, process::ProcessHost,
        queued_prompts_do_not_outlive_their_server,
    },
};
use shaman::protocol::{
    AdmitPromptRequest, CreateSessionRequest, InitialPrompt, PromptDelivery, PromptId,
    PromptStatus, SessionSnapshot, TurnStatus,
};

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

async fn case(channel: &str, stop: Stop, reading: Reading) {
    let codex = ScriptedCodex::new(CODEX);
    let mut host =
        ProcessHost::new("SHAMAN_CODEX_PATH", codex.executable(), channel).discovering_no_models();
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
        let mut host = ProcessHost::new("SHAMAN_CODEX_PATH", codex.executable(), channel)
            .discovering_no_models();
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
