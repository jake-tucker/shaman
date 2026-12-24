//! A steer its Provider has not taken when the Turn it was to steer settles,
//! on a real `shaman __server` process running a scripted Claude (#811, ADR
//! 0087), as far as Claude can hold one waiting: through a Turn's start, the
//! one place Claude's adapter waits on the CLI before it takes a steer. The
//! cases are the shared ones in [`crate::support::waiting_steer`].
//!
//! Claude's adapter starts a Turn by writing the Prompt to the loop's stdin,
//! but it first asks the CLI to change its permission mode where the
//! Session's posture says another than the loop runs under, and waits on that
//! answer (`begin_loop` in `crates/shaman-server/src/provider/claude/session.rs`). A posture
//! pinned while the first Turn works, whose live change the CLI refuses, is
//! asked for again as the next Turn starts, and this script holds that
//! answer: a steer sent meanwhile waits through the start, standing in the
//! Turn that takes it alone, or is withdrawn with the Turn where the CLI then
//! refuses the change and the start fails with it.
//!
//! The other cases cannot be held here. The adapter records a steer delivered
//! as soon as it is written to the running loop's stdin (`steer_turn`), so
//! nothing the CLI later says of it refuses it; it refuses one itself only
//! where it binds a Skill Invocation, which admission and promotion already
//! refuse a steer to Claude, where its stdin write fails, which is the
//! connection lost, and where no loop is running, which while Shaman's Turn
//! works is only the instant between the CLI's `result` and Shaman reading
//! it, a race no script holds open. So the refused, several-waiting,
//! refused-again, interrupted, lost-connection and taken-back cases, each of
//! which begins with a steer its Provider refused, have nothing to wait; the
//! Codex and Copilot suites run every one, and the store's own tests hold the
//! rule with no Provider at all (`crates/shaman-server/src/sessions/waiting_steers_tests.rs`).

use crate::claude_integration::support::{
    CLAUDE_MODELS, ScriptedClaude, crashing_errand_preamble, discovery_arms, interrupt_arm,
    user_turn_arm,
};
use crate::support::{
    queued_at_stop::process::ProcessHost,
    waiting_steer::{
        Case, HeldStart, a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it, marked,
    },
};
use shaman::protocol::{ApprovalPosture, ClaudePermissionMode};

/// What Claude plays for a user message, as the promoted-prompt suite's
/// Claude does: one carrying the hold mark starts a loop and leaves it
/// running; while a loop is held a steer adds nothing, but one carrying the
/// release mark ends it; with no loop held a Prompt is answered at once.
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

/// What Claude does with a change of permission mode: it refuses the first,
/// the live change asked while the first Turn works, and holds its answer to
/// the next, asked as the next Turn starts, until a file named for its log
/// with `.go` after it exists, then answers it, or refuses it where the file
/// says `refuse`.
const POSTURE: &str = r#"    *'"subtype":"set_permission_mode"'*)
      posture_updates=$(( ${posture_updates:-0} + 1 ))
      refused='{"type":"control_response","response":{"subtype":"error","request_id":"'"$request_id"'","error":"fixture refused the mode"}}'
      if [ "$posture_updates" -eq 1 ]; then
        emit "$refused"
      else
        while [ ! -e "$CLAUDE_FIXTURE_LOG.go" ]; do sleep 0.01; done
        if grep -q refuse "$CLAUDE_FIXTURE_LOG.go"; then
          emit "$refused"
        else
          emit '{"type":"control_response","response":{"subtype":"success","request_id":"'"$request_id"'","response":{}}}'
        fi
      fi
      ;;
"#;

/// The result a loop stopped by an interrupt ends with.
const ABORTED: &str = r#"      held=
      emit '{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming","session_id":"prov-session"}'
"#;

/// A Claude that runs no Errand, changes its permission mode as [`POSTURE`]
/// says, plays [`TIMELINE`] for every user message, and ends the loop it is
/// asked to interrupt. Written through [`marked`].
fn claude() -> ScriptedClaude {
    ScriptedClaude::with_preamble(
        &crashing_errand_preamble(),
        &marked(&format!(
            "{}{}{}{}",
            discovery_arms(CLAUDE_MODELS),
            POSTURE,
            interrupt_arm(ABORTED),
            user_turn_arm(TIMELINE),
        )),
    )
}

/// The posture the reader pins while the first Turn works.
const POSTURE_PINNED: ApprovalPosture = ApprovalPosture::Claude {
    permission_mode: ClaudePermissionMode::AcceptEdits,
};

async fn case(channel: &str, case: Case) {
    let claude = claude();
    let mut host = ProcessHost::new("SHAMAN_CLAUDE_PATH", claude.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it(
        &mut host,
        claude.log(),
        &workspace,
        case,
    )
    .await;
}

#[tokio::test]
async fn a_steer_waiting_through_claudes_start_stands_only_in_the_turn_that_took_it() {
    case(
        "claude-waiting-steer-through-start",
        Case::ThroughTheStart(HeldStart::PostureChange(POSTURE_PINNED)),
    )
    .await;
}

#[tokio::test]
async fn a_steer_waiting_through_a_start_claude_refuses_is_withdrawn_with_the_failed_turn() {
    case(
        "claude-waiting-steer-through-failed-start",
        Case::ThroughAFailedStart(HeldStart::PostureChange(POSTURE_PINNED)),
    )
    .await;
}
