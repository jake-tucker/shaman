//! Prompts waiting behind a working Turn when a real `shaman __server` process
//! running a scripted Copilot stops, each way a process can: killed outright,
//! killed at the moment of an admission, signalled, stopped by its reader, and
//! replaced (#804, ADR 0029). The cases themselves, and the probe they come
//! from, are the shared ones in [`crate::support::queued_at_stop`].

use crate::copilot_integration::support::{
    ScriptedCopilot, abort_arm, conversation_arms, resume_session_arm, send_arm, skills_reload_arm,
};
use crate::support::queued_at_stop::{
    Reading, Stop, a_steer_waiting_on_the_working_turn_is_withdrawn, marked, process::ProcessHost,
    queued_prompts_do_not_outlive_their_server,
};

/// What Copilot plays for a Prompt: nothing more for one carrying the hold
/// mark, so its Turn stays open, and an answer and an idle at once for every
/// other.
const TIMELINE: &str = r#"      case "$body" in
        *__HOLD__*) : ;;
        *)
          event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Answered"}'
          event "i$id" session.idle '{}'
          ;;
      esac
"#;

/// What Copilot does with a steer carrying the unanswered mark: nothing at
/// all, not even answer the request, so the Prompt waits on it.
const UNANSWERED_STEER: &str = r#"    *__UNANSWERED__*)
      :
      ;;
"#;

/// A Copilot that opens and resumes its Session, leaves unanswered a steer
/// carrying the unanswered mark, plays [`TIMELINE`] for every other Prompt,
/// and settles the loop it is asked to abort. Written through [`marked`].
fn copilot() -> ScriptedCopilot {
    ScriptedCopilot::new(&marked(&format!(
        "{}{}{}{}{}{}",
        UNANSWERED_STEER,
        conversation_arms(),
        resume_session_arm(),
        skills_reload_arm(),
        abort_arm("      event \"a$id\" session.idle '{\"aborted\":true}'\n"),
        send_arm(TIMELINE),
    )))
}

fn host<'a>(agent: &'a std::path::Path, channel: &str) -> ProcessHost<'a> {
    ProcessHost::new("SHAMAN_COPILOT_PATH", agent, channel)
}

async fn case(channel: &str, stop: Stop, reading: Reading) {
    let copilot = copilot();
    let mut host = host(copilot.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    queued_prompts_do_not_outlive_their_server(&mut host, copilot.log(), &workspace, stop, reading)
        .await;
}

async fn steer_case(channel: &str, stop: Stop) {
    let copilot = copilot();
    let mut host = host(copilot.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    a_steer_waiting_on_the_working_turn_is_withdrawn(&mut host, copilot.log(), &workspace, stop)
        .await;
}

#[tokio::test]
async fn a_crash_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("copilot-queued-at-crash", Stop::Crash, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_crash_at_admission_leaves_no_prompt_waiting_whatever_storage_took() {
    case(
        "copilot-queued-at-crash-at-admission",
        Stop::CrashAtAdmission,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_signal_withdraws_the_prompts_queued_behind_the_working_turn() {
    case("copilot-queued-at-signal", Stop::Signal, Reading::AtOnce).await;
}

#[tokio::test]
async fn a_manual_stop_withdraws_the_prompts_queued_behind_the_working_turn() {
    case(
        "copilot-queued-at-manual-stop",
        Stop::Manual,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_replacement_withdraws_the_prompts_queued_behind_the_working_turn() {
    case(
        "copilot-queued-at-replacement",
        Stop::Replacement,
        Reading::AtOnce,
    )
    .await;
}

#[tokio::test]
async fn a_session_left_unread_through_a_server_is_withdrawn_from_as_it_is_first_read() {
    case(
        "copilot-queued-left-unread",
        Stop::Crash,
        Reading::LeftUnread,
    )
    .await;
}

#[tokio::test]
async fn a_steer_waiting_on_the_working_turn_is_withdrawn_at_a_crash() {
    steer_case("copilot-steering-at-crash", Stop::Crash).await;
}

#[tokio::test]
async fn a_steer_waiting_on_the_working_turn_is_withdrawn_at_a_replacement() {
    steer_case("copilot-steering-at-replacement", Stop::Replacement).await;
}
