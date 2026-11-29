//! A queued Prompt promoted to steer ("Steer now") on a real `shaman
//! __server` process running a scripted Codex reaches Codex as a
//! `turn/steer` at once and stands in the Turn it steered (#810). The cases
//! themselves, and the probe they come from, are the shared ones in
//! [`crate::support::promoted_prompt`].

use crate::codex_integration::support::ScriptedCodex;
use crate::support::{
    promoted_prompt::{Case, a_promoted_prompt_reaches_its_agent},
    queued_at_stop::{marked, process::ProcessHost},
};

/// A Codex that begins every Turn it is asked for, holds open the Turn of a
/// Prompt carrying the hold mark and completes every other at once, accepts
/// every `turn/steer`, completing the Turn a steer carrying the release mark
/// reaches, and settles a Turn it is asked to interrupt. Written through
/// [`marked`].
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
        *__HOLD__*) : ;;
        *)
          printf '{"method":"item/completed","params":{"threadId":"native-thread","turnId":"native-turn-%s","item":{"type":"agentMessage","id":"message-%s","text":"Answer %s."}}}\n' "$turn" "$turn" "$turn"
          printf '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"native-turn-%s","status":"completed","items":[]}}}\n' "$turn"
          ;;
      esac
      ;;
    *'"method":"turn/steer"'*)
      turn=$(cat "$CODEX_FIXTURE_ATTEMPTS")
      printf '{"id":%s,"result":{"turnId":"native-turn-%s"}}\n' "$id" "$turn"
      case "$line" in
        *__RELEASE__*)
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

async fn case(channel: &str, case: Case) {
    let codex = ScriptedCodex::new(&marked(CODEX));
    let mut host =
        ProcessHost::new("SHAMAN_CODEX_PATH", codex.executable(), channel).discovering_no_models();
    let workspace = host.workspace.path().to_owned();
    a_promoted_prompt_reaches_its_agent(&mut host, codex.log(), &workspace, case).await;
}

#[tokio::test]
async fn a_prompt_admitted_to_steer_reaches_codex_at_once() {
    case("promoted-control-steer", Case::AdmittedAsSteer).await;
}

#[tokio::test]
async fn a_prompt_left_queued_begins_the_next_turn() {
    case("promoted-control-queued", Case::LeftQueued).await;
}

#[tokio::test]
async fn a_promoted_prompt_reaches_codex_at_once() {
    case("promoted", Case::Promoted).await;
}

#[tokio::test]
async fn a_prompt_promoted_twice_reaches_codex_once() {
    case("promoted-twice", Case::PromotedTwice).await;
}

#[tokio::test]
async fn a_promoted_prompt_and_a_later_steer_reach_codex_in_the_order_written() {
    case("promoted-then-steer", Case::PromotedThenSteer).await;
}

#[tokio::test]
async fn a_promoted_prompt_steers_and_the_one_queued_behind_begins_the_next_turn() {
    case("promoted-with-queued", Case::PromotedWithAnotherQueued).await;
}

#[tokio::test]
async fn a_promoted_prompt_reaches_codex_before_an_interrupt() {
    case("promoted-then-interrupted", Case::PromotedThenInterrupted).await;
}
