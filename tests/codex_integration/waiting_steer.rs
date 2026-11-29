//! A steer its Provider has not taken when the Turn it was to steer settles,
//! on a real `shaman __server` process running a scripted Codex (#811, ADR
//! 0087): never recorded in a Turn that did not take it, it begins the next
//! Turn where its Turn completed and is withdrawn where it failed or was
//! interrupted. The cases themselves are the shared ones in
//! [`crate::support::waiting_steer`].
//!
//! Every case runs here, the start held by the stall mark. Codex answers each `turn/steer`, so a steer it
//! refuses is a real refusal, and it answers every one reaching it once its
//! Turn is over with "no active turn to steer", as Codex does; a steer sent
//! while a Turn's start is unanswered is read after the Turn's closing
//! event, or refused so, and begins the next Turn either way.

use crate::codex_integration::support::ScriptedCodex;
use crate::support::{
    queued_at_stop::process::ProcessHost,
    waiting_steer::{
        Case, HeldStart, a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it, marked,
    },
};

/// A Codex that begins every Turn it is asked for, holding its answer to a
/// start carrying the stall mark until a file named for its log with `.go`
/// after it exists, and then refusing it where the file says `refuse`. It holds open the Turn of a Prompt carrying the hold
/// mark and completes every other at once. While a Turn works it accepts a
/// steer, completing the Turn on one carrying the release mark, but refuses
/// one carrying the refuse mark, and one carrying the refuse-first mark
/// until the first held Turn has been released; it answers no steer carrying
/// the unanswered mark, and exits on one carrying the crash mark. With no
/// Turn working it refuses every steer, and it settles a Turn it is asked to
/// interrupt. Written through [`marked`].
const CODEX: &str = r#"#!/bin/sh
printf '%s\n' "$$" > "$CODEX_FIXTURE_PID"
working=
released=
completed() {
  printf '{"method":"turn/completed","params":{"threadId":"native-thread","turn":{"id":"native-turn-%s","status":"%s","items":[]}}}\n' "$1" "$2"
}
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
      case "$line" in
        *__STALL__*)
          while [ ! -e "$CODEX_FIXTURE_LOG.go" ]; do sleep 0.01; done
          if grep -q refuse "$CODEX_FIXTURE_LOG.go"; then
            working=
            printf '{"id":%s,"error":{"code":-32600,"message":"fixture refused the start"}}\n' "$id"
            continue
          fi
          ;;
      esac
      printf '{"id":%s,"result":{"turn":{"id":"native-turn-%s"}}}\n' "$id" "$turn"
      printf '{"method":"item/started","params":{"threadId":"native-thread","turnId":"native-turn-%s","item":{"type":"agentMessage","id":"message-%s","text":""}}}\n' "$turn" "$turn"
      case "$line" in
        *__HOLD__*)
          working=1
          ;;
        *)
          working=
          printf '{"method":"item/completed","params":{"threadId":"native-thread","turnId":"native-turn-%s","item":{"type":"agentMessage","id":"message-%s","text":"Answer %s."}}}\n' "$turn" "$turn" "$turn"
          completed "$turn" completed
          ;;
      esac
      ;;
    *'"method":"turn/steer"'*)
      turn=$(cat "$CODEX_FIXTURE_ATTEMPTS")
      refuse='{"id":'"$id"',"error":{"code":-32600,"message":"fixture refused the steer"}}'
      accept='{"id":'"$id"',"result":{"turnId":"native-turn-'"$turn"'"}}'
      case "$line" in
        *__CRASH__*)
          exit 29
          ;;
        *__UNANSWERED__*)
          :
          ;;
        *)
          if [ -z "$working" ]; then
            printf '{"id":%s,"error":{"code":-32600,"message":"no active turn to steer"}}\n' "$id"
          else
            case "$line" in
              *__REFUSE__*)
                printf '%s\n' "$refuse"
                ;;
              *__REFUSE_FIRST__*)
                if [ -z "$released" ]; then
                  printf '%s\n' "$refuse"
                else
                  printf '%s\n' "$accept"
                fi
                ;;
              *__RELEASE__*)
                printf '%s\n' "$accept"
                working=
                released=1
                completed "$turn" completed
                ;;
              *)
                printf '%s\n' "$accept"
                ;;
            esac
          fi
          ;;
      esac
      ;;
    *'"method":"turn/interrupt"'*)
      turn=$(cat "$CODEX_FIXTURE_ATTEMPTS")
      working=
      released=1
      completed "$turn" interrupted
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
    a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it(
        &mut host,
        codex.log(),
        &workspace,
        case,
    )
    .await;
}

#[tokio::test]
async fn a_steer_codex_refused_begins_the_next_turn_ahead_of_the_queue() {
    case("waiting-steer-refused", Case::RefusedThenCompleted).await;
}

#[tokio::test]
async fn steers_waiting_together_begin_and_steer_the_next_turn_in_the_order_written() {
    case("waiting-steer-several", Case::SeveralWaiting).await;
}

#[tokio::test]
async fn a_steer_refused_again_by_the_turn_it_comes_to_steer_begins_the_one_after() {
    case("waiting-steer-refused-again", Case::RefusedAgain).await;
}

#[tokio::test]
async fn a_refused_steer_is_withdrawn_with_the_interrupted_turn() {
    case("waiting-steer-interrupted", Case::RefusedThenInterrupted).await;
}

#[tokio::test]
async fn a_refused_steer_is_withdrawn_with_the_turn_a_lost_connection_fails() {
    case(
        "waiting-steer-connection-lost",
        Case::RefusedThenConnectionLost,
    )
    .await;
}

#[tokio::test]
async fn a_refused_steer_is_taken_back_and_one_codex_is_asked_about_is_not() {
    case("waiting-steer-taken-back", Case::RefusedTakenBack).await;
}

#[tokio::test]
async fn a_steer_waiting_through_codexs_start_stands_only_in_the_turn_that_took_it() {
    case(
        "waiting-steer-through-start",
        Case::ThroughTheStart(HeldStart::Stalled),
    )
    .await;
}

#[tokio::test]
async fn a_steer_waiting_through_a_start_codex_refuses_is_withdrawn_with_the_failed_turn() {
    case(
        "waiting-steer-through-failed-start",
        Case::ThroughAFailedStart(HeldStart::Stalled),
    )
    .await;
}
