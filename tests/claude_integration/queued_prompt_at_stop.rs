//! Prompts waiting behind a working Turn when a real `shaman __server` process
//! running a scripted Claude stops, each way a process can: killed outright,
//! killed at the moment of an admission, signalled, stopped by its reader, and
//! replaced (#804, ADR 0029). The cases themselves, and the probe they come
//! from, are the shared ones in [`crate::support::queued_at_stop`].
//!
//! The probe's control, a steer left waiting on the Agent at the stop, is not
//! run here, because no scripted Claude can hold a steer waiting: the adapter
//! writes a steer to the running loop's stdin as another user message, and
//! once that write is done the Session records the steer delivered
//! (`steer_turn` in `crates/shaman-server/src/provider/claude/session.rs`, and the steer's
//! delivery in `crates/shaman-server/src/provider/orchestration.rs`). Under Claude a steer waits
//! only in the instant before it is written, which no test can stop a Server
//! in.

use crate::claude_integration::support::{
    CLAUDE_MODELS, ScriptedClaude, crashing_errand_preamble, discovery_arms, interrupt_arm,
    user_turn_arm,
};
use crate::support::queued_at_stop::{
    Reading, Stop, marked, process::ProcessHost, queued_prompts_do_not_outlive_their_server,
};

/// What Claude plays for a Prompt: the loop's start and nothing more for one
/// carrying the hold mark, so its Turn stays open, and an answer and a result
/// at once for every other.
const TIMELINE: &str = r#"      case "$line" in
        *__HOLD__*)
          emit '{"type":"system","subtype":"init","session_id":"prov-session","model":"claude-fixture-1"}'
          ;;
        *)
          emit '{"type":"system","subtype":"init","session_id":"prov-session","model":"claude-fixture-1"}'
          emit '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Answered"}]},"parent_tool_use_id":null,"session_id":"prov-session"}'
          emit '{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"num_turns":1,"result":"Answered","session_id":"prov-session"}'
          ;;
      esac
"#;

/// The result a loop stopped by an interrupt ends with.
const ABORTED: &str = r#"      emit '{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","session_id":"prov-session"}'
"#;

/// A Claude that runs no Errand, plays [`TIMELINE`] for every Prompt its
/// conversation receives, resumed or not, and ends the loop it is asked to
/// interrupt. Written through [`marked`].
fn claude() -> ScriptedClaude {
    ScriptedClaude::with_preamble(
        &crashing_errand_preamble(),
        &marked(&format!(
            "{}{}{}",
            discovery_arms(CLAUDE_MODELS),
            interrupt_arm(ABORTED),
            user_turn_arm(TIMELINE),
        )),
    )
}

fn host<'a>(agent: &'a std::path::Path, channel: &str) -> ProcessHost<'a> {
    ProcessHost::new("SHAMAN_CLAUDE_PATH", agent, channel)
}

async fn case(channel: &str, stop: Stop, reading: Reading) {
    let claude = claude();
    let mut host = host(claude.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    queued_prompts_do_not_outlive_their_server(&mut host, claude.log(), &workspace, stop, reading)
        .await;
}

#[tokio::test]
async fn a_crash_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("claude-queued-at-crash", Stop::Crash, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_crash_at_admission_leaves_no_prompt_waiting_whatever_storage_took() {
    case(
        "claude-queued-at-crash-at-admission",
        Stop::CrashAtAdmission,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_signal_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("claude-queued-at-signal", Stop::Signal, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_manual_stop_withdraws_the_prompts_queued_behind_the_working_turn() {
    case(
        "claude-queued-at-manual-stop",
        Stop::Manual,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_replacement_withdraws_the_prompts_queued_behind_the_working_turn() {
    case(
        "claude-queued-at-replacement",
        Stop::Replacement,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_session_left_unread_through_a_server_is_withdrawn_from_as_it_is_first_read() {
    case(
        "claude-queued-left-unread",
        Stop::Crash,
        Reading::LeftUnread,
    )
    .await;
}
