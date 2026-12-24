//! A queued Prompt promoted to steer ("Steer now") on a real `shaman
//! __server` process running a scripted Claude reaches Claude at once, as
//! another user message on the running loop's stdin, and stands in the Turn
//! it steered (#810). The cases themselves, and the probe they come from,
//! are the shared ones in [`crate::support::promoted_prompt`].
//!
//! Every case runs here, but a scripted Claude cannot show a promoted steer
//! waiting on its Agent: the adapter records a steer delivered as soon as it
//! is written to the loop's stdin (`steer_turn` in
//! `crates/shaman-server/src/provider/claude/session.rs`), so "given at once" and "delivered" are
//! the same moment under Claude, and a case reads both as one. This scripted
//! CLI reports no message's lifecycle, so every `result` settles the Turn,
//! as it does for a CLI that reports none.

use crate::claude_integration::support::{
    CLAUDE_MODELS, ScriptedClaude, crashing_errand_preamble, discovery_arms, interrupt_arm,
    user_turn_arm,
};
use crate::support::{
    promoted_prompt::{Case, a_promoted_prompt_reaches_its_agent},
    queued_at_stop::{marked, process::ProcessHost},
};

/// What Claude plays for a user message, which is how a Prompt beginning a
/// Turn and a steer of it alike reach the loop. One carrying the hold mark
/// starts a loop and leaves it running. While a loop is held, a steer adds
/// nothing, so the Turn keeps working, but one carrying the release mark
/// ends it with an answer and a result. With no loop held, a Prompt is
/// answered at once.
const TIMELINE: &str = r#"      case "$line" in
        *__HOLD__*)
          held=1
          emit '{"type":"system","subtype":"init","session_id":"prov-session","model":"claude-fixture-1"}'
          ;;
        *__RELEASE__*)
          held=
          emit '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Released"}]},"parent_tool_use_id":null,"session_id":"prov-session"}'
          emit '{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"num_turns":1,"result":"Released","session_id":"prov-session"}'
          ;;
        *)
          if [ -z "$held" ]; then
            emit '{"type":"system","subtype":"init","session_id":"prov-session","model":"claude-fixture-1"}'
            emit '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Answered"}]},"parent_tool_use_id":null,"session_id":"prov-session"}'
            emit '{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"num_turns":1,"result":"Answered","session_id":"prov-session"}'
          fi
          ;;
      esac
"#;

/// The result a loop stopped by an interrupt ends with, which lets go of the
/// held loop.
const ABORTED: &str = r#"      held=
      emit '{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","session_id":"prov-session"}'
"#;

/// A Claude that runs no Errand, plays [`TIMELINE`] for every user message
/// its conversation receives, and ends the loop it is asked to interrupt.
/// Written through [`marked`].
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

async fn case(channel: &str, case: Case) {
    let claude = claude();
    let mut host = ProcessHost::new("SHAMAN_CLAUDE_PATH", claude.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    a_promoted_prompt_reaches_its_agent(&mut host, claude.log(), &workspace, case).await;
}

#[tokio::test]
async fn a_prompt_admitted_to_steer_reaches_claude_at_once() {
    case("claude-promoted-control-steer", Case::AdmittedAsSteer).await;
}

#[tokio::test]
async fn a_prompt_left_queued_begins_the_next_turn() {
    case("claude-promoted-control-queued", Case::LeftQueued).await;
}

#[tokio::test]
async fn a_promoted_prompt_reaches_claude_at_once() {
    case("claude-promoted", Case::Promoted).await;
}

#[tokio::test]
async fn a_prompt_promoted_twice_reaches_claude_once() {
    case("claude-promoted-twice", Case::PromotedTwice).await;
}

#[tokio::test]
async fn a_promoted_prompt_and_a_later_steer_reach_claude_in_the_order_written() {
    case("claude-promoted-then-steer", Case::PromotedThenSteer).await;
}

#[tokio::test]
async fn a_promoted_prompt_steers_and_the_one_queued_behind_begins_the_next_turn() {
    case(
        "claude-promoted-with-queued",
        Case::PromotedWithAnotherQueued,
    )
    .await;
}

#[tokio::test]
async fn a_promoted_prompt_reaches_claude_before_an_interrupt() {
    case(
        "claude-promoted-then-interrupted",
        Case::PromotedThenInterrupted,
    )
    .await;
}
