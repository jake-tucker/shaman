//! Prompts waiting behind a working Turn when a real `shaman __server` process
//! running a scripted Codex stops, each way a process can: killed outright,
//! killed at the moment of an admission, signalled, stopped by its reader, and
//! replaced (#804, ADR 0029). The cases themselves, and the probe they come from, are the shared ones in
//! [`crate::support::queued_at_stop`].

use crate::codex_integration::support::ScriptedCodex;
use crate::support::queued_at_stop::{
    Reading, Stop, a_steer_waiting_on_the_working_turn_is_withdrawn, marked, process::ProcessHost,
    queued_prompts_do_not_outlive_their_server,
};

/// A Codex that begins every Turn it is asked for, holds open the Turn of a
/// Prompt carrying the hold mark and completes every other at once, and
/// settles a Turn it is asked to interrupt. It answers no steer at all, so a
/// Prompt steering the held Turn waits on it. Written through [`marked`].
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
        *__HOLD__*)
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

fn host<'a>(agent: &'a std::path::Path, channel: &str) -> ProcessHost<'a> {
    ProcessHost::new("SHAMAN_CODEX_PATH", agent, channel).discovering_no_models()
}

async fn case(channel: &str, stop: Stop, reading: Reading) {
    let codex = ScriptedCodex::new(&marked(CODEX));
    let mut host = host(codex.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    queued_prompts_do_not_outlive_their_server(&mut host, codex.log(), &workspace, stop, reading)
        .await;
}

async fn steer_case(channel: &str, stop: Stop) {
    let codex = ScriptedCodex::new(&marked(CODEX));
    let mut host = host(codex.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    a_steer_waiting_on_the_working_turn_is_withdrawn(&mut host, codex.log(), &workspace, stop)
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

#[tokio::test]
async fn a_steer_waiting_on_the_working_turn_is_withdrawn_at_a_crash() {
    steer_case("steering-at-crash", Stop::Crash).await;
}

#[tokio::test]
async fn a_steer_waiting_on_the_working_turn_is_withdrawn_at_a_replacement() {
    steer_case("steering-at-replacement", Stop::Replacement).await;
}
