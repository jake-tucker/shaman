//! A queued Prompt promoted to steer ("Steer now") on a real `shaman
//! __server` process running a scripted Copilot reaches Copilot as an
//! immediate `session.send` at once and stands in the Turn it steered
//! (#810). The cases themselves, and the probe they come from, are the
//! shared ones in [`crate::support::promoted_prompt`].

use crate::copilot_integration::support::{
    ScriptedCopilot, abort_arm, conversation_arms, resume_session_arm, send_arm, skills_reload_arm,
};
use crate::support::{
    promoted_prompt::{Case, a_promoted_prompt_reaches_its_agent},
    queued_at_stop::{marked, process::ProcessHost},
};

/// What Copilot plays for a `session.send`: for a steer, sent `immediate`,
/// nothing more, so the Turn keeps working, but for one carrying the release
/// mark, which ends it; for a Prompt beginning a Turn, nothing more where it
/// carries the hold mark, so its Turn stays open, and an answer and an idle
/// at once for every other.
const TIMELINE: &str = r#"      case "$body" in
        *'"mode":"immediate"'*)
          case "$body" in
            *__RELEASE__*)
              event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Released"}'
              event "i$id" session.idle '{}'
              ;;
          esac
          ;;
        *__HOLD__*) : ;;
        *)
          event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Answered"}'
          event "i$id" session.idle '{}'
          ;;
      esac
"#;

/// A Copilot that opens and resumes its Session, plays [`TIMELINE`] for
/// every Prompt, and settles the loop it is asked to abort. Written through
/// [`marked`].
fn copilot() -> ScriptedCopilot {
    ScriptedCopilot::new(&marked(&format!(
        "{}{}{}{}{}",
        conversation_arms(),
        resume_session_arm(),
        skills_reload_arm(),
        abort_arm("      event \"a$id\" session.idle '{\"aborted\":true}'\n"),
        send_arm(TIMELINE),
    )))
}

async fn case(channel: &str, case: Case) {
    let copilot = copilot();
    let mut host = ProcessHost::new("SHAMAN_COPILOT_PATH", copilot.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    a_promoted_prompt_reaches_its_agent(&mut host, copilot.log(), &workspace, case).await;
}

#[tokio::test]
async fn a_prompt_admitted_to_steer_reaches_copilot_at_once() {
    case("copilot-promoted-control-steer", Case::AdmittedAsSteer).await;
}

#[tokio::test]
async fn a_prompt_left_queued_begins_the_next_turn() {
    case("copilot-promoted-control-queued", Case::LeftQueued).await;
}

#[tokio::test]
async fn a_promoted_prompt_reaches_copilot_at_once() {
    case("copilot-promoted", Case::Promoted).await;
}

#[tokio::test]
async fn a_prompt_promoted_twice_reaches_copilot_once() {
    case("copilot-promoted-twice", Case::PromotedTwice).await;
}

#[tokio::test]
async fn a_promoted_prompt_and_a_later_steer_reach_copilot_in_the_order_written() {
    case("copilot-promoted-then-steer", Case::PromotedThenSteer).await;
}

#[tokio::test]
async fn a_promoted_prompt_steers_and_the_one_queued_behind_begins_the_next_turn() {
    case(
        "copilot-promoted-with-queued",
        Case::PromotedWithAnotherQueued,
    )
    .await;
}

#[tokio::test]
async fn a_promoted_prompt_reaches_copilot_before_an_interrupt() {
    case(
        "copilot-promoted-then-interrupted",
        Case::PromotedThenInterrupted,
    )
    .await;
}
