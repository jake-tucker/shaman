//! A steer its Provider has not taken when the Turn it was to steer settles,
//! on a real `shaman __server` process running a scripted Copilot (#811, ADR
//! 0087): never recorded in a Turn that did not take it, it begins the next
//! Turn where its Turn completed and is withdrawn where it failed or was
//! interrupted. The cases themselves are the shared ones in
//! [`crate::support::waiting_steer`].
//!
//! Every case runs here, the start held by the stall mark. Copilot answers each immediate `session.send`, so a
//! steer it refuses is a real refusal of the request. Copilot's own send
//! names no Turn, and one reaching it once its loop has stopped is no
//! refusal: it runs a loop of its own, which this script plays as an answer
//! and an idle. So a steer sent while a Turn's start is unanswered is either
//! refused by the adapter, its Turn over, and begins the next Turn, or taken
//! into the Turn it was sent to; the case holds what both have in common,
//! that it stands in the Turn that took it and no other. What Copilot does
//! with a steer it accepts as its loop ends is #813's.

use crate::copilot_integration::support::{
    ScriptedCopilot, abort_arm, conversation_arms, resume_session_arm, send_arm, skills_reload_arm,
};
use crate::support::{
    queued_at_stop::process::ProcessHost,
    waiting_steer::{
        Case, HeldStart, a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it, marked,
    },
};

/// What Copilot does with a `session.send`. A steer, sent `immediate`, is
/// accepted while a Turn works, its Turn ending on one carrying the release
/// mark, but refused where it carries the refuse mark, or the refuse-first
/// mark until the first held Turn has been released; one carrying the
/// unanswered mark is never answered, and one carrying the crash mark ends
/// the process. With no Turn working a steer runs a loop of its own, as
/// Copilot does. A Prompt beginning a Turn waits to be answered, where it
/// carries the stall mark, until a file named for the log with `.go` after it
/// exists, and is then refused where the file says `refuse`; its Turn stays open where it carries the hold mark, and is
/// answered and idles at once otherwise.
const SEND: &str = r#"    *'"method":"session.send"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      accepted='{"jsonrpc":"2.0","id":'"$id"',"result":{"messageId":"fixture-message"}}'
      refused='{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32603,"message":"fixture refused the steer"}}'
      case "$body" in
        *'"mode":"immediate"'*)
          case "$body" in
            *__CRASH__*)
              exit 29
              ;;
            *__UNANSWERED__*)
              :
              ;;
            *)
              if [ -z "$working" ]; then
                reply "$accepted"
                event fixture-user-message user.message '{"content":"","messageId":"fixture-message","delivery":"idle"}'
                event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Answered"}'
                event "i$id" session.idle '{}'
              else
                case "$body" in
                  *__REFUSE__*)
                    reply "$refused"
                    ;;
                  *__REFUSE_FIRST__*)
                    if [ -z "$released" ]; then
                      reply "$refused"
                    else
                      reply "$accepted"
                      event fixture-user-message user.message '{"content":"","messageId":"fixture-message","delivery":"immediate"}'
                    fi
                    ;;
                  *__RELEASE__*)
                    reply "$accepted"
                    event fixture-user-message user.message '{"content":"","messageId":"fixture-message","delivery":"immediate"}'
                    working=
                    released=1
                    event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Released"}'
                    event "i$id" session.idle '{}'
                    ;;
                  *)
                    reply "$accepted"
                    event fixture-user-message user.message '{"content":"","messageId":"fixture-message","delivery":"immediate"}'
                    ;;
                esac
              fi
              ;;
          esac
          ;;
        *)
          case "$body" in
            *__STALL__*)
              while [ ! -e "$COPILOT_FIXTURE_LOG.go" ]; do sleep 0.01; done
              ;;
          esac
          case "$body" in
            *__STALL__*)
              if grep -q refuse "$COPILOT_FIXTURE_LOG.go"; then
                start_refused=1
              fi
              ;;
          esac
          if [ -n "$start_refused" ]; then
            start_refused=
            reply '{"jsonrpc":"2.0","id":'"$id"',"error":{"code":-32603,"message":"fixture refused the start"}}'
          else
            reply "$accepted"
            event fixture-user-message user.message '{"content":"","messageId":"fixture-message","delivery":"idle"}'
            case "$body" in
              *__HOLD__*)
                working=1
                ;;
              *)
                event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Answered"}'
                event "i$id" session.idle '{}'
                ;;
            esac
          fi
          ;;
      esac
      ;;
"#;

/// What Copilot plays for a `session.sendAndWait`, which no Turn of these
/// cases asks: an answer and an idle at once.
const ANSWERED: &str = r#"      event "m$id" assistant.message '{"messageId":"m'"$id"'","content":"Answered"}'
      event "i$id" session.idle '{}'
"#;

/// A Copilot that opens and resumes its Session, answers every
/// `session.send` as [`SEND`] says, and settles the loop it is asked to
/// abort. Written through [`marked`].
fn copilot() -> ScriptedCopilot {
    ScriptedCopilot::new(&marked(&format!(
        "{}{}{}{}{}{}",
        SEND,
        conversation_arms(),
        resume_session_arm(),
        skills_reload_arm(),
        abort_arm(
            "      working=\n      released=1\n      event \"a$id\" session.idle '{\"aborted\":true}'\n"
        ),
        send_arm(ANSWERED),
    )))
}

async fn case(channel: &str, case: Case) {
    let copilot = copilot();
    let mut host = ProcessHost::new("SHAMAN_COPILOT_PATH", copilot.executable(), channel);
    let workspace = host.workspace.path().to_owned();
    a_waiting_steer_is_never_recorded_in_a_turn_that_did_not_take_it(
        &mut host,
        copilot.log(),
        &workspace,
        case,
    )
    .await;
}

#[tokio::test]
async fn a_steer_copilot_refused_begins_the_next_turn_ahead_of_the_queue() {
    case("copilot-waiting-steer-refused", Case::RefusedThenCompleted).await;
}

#[tokio::test]
async fn steers_waiting_together_begin_and_steer_the_next_turn_in_the_order_written() {
    case("copilot-waiting-steer-several", Case::SeveralWaiting).await;
}

#[tokio::test]
async fn a_steer_refused_again_by_the_turn_it_comes_to_steer_begins_the_one_after() {
    case("copilot-waiting-steer-refused-again", Case::RefusedAgain).await;
}

#[tokio::test]
async fn a_refused_steer_is_withdrawn_with_the_interrupted_turn() {
    case(
        "copilot-waiting-steer-interrupted",
        Case::RefusedThenInterrupted,
    )
    .await;
}

#[tokio::test]
async fn a_refused_steer_is_withdrawn_with_the_turn_a_lost_connection_fails() {
    case(
        "copilot-waiting-steer-connection-lost",
        Case::RefusedThenConnectionLost,
    )
    .await;
}

#[tokio::test]
async fn a_refused_steer_is_taken_back_and_one_copilot_is_asked_about_is_not() {
    case("copilot-waiting-steer-taken-back", Case::RefusedTakenBack).await;
}

#[tokio::test]
async fn a_steer_waiting_through_copilots_start_stands_only_in_the_turn_that_took_it() {
    case(
        "copilot-waiting-steer-through-start",
        Case::ThroughTheStart(HeldStart::Stalled),
    )
    .await;
}

#[tokio::test]
async fn a_steer_waiting_through_a_start_copilot_refuses_is_withdrawn_with_the_failed_turn() {
    case(
        "copilot-waiting-steer-through-failed-start",
        Case::ThroughAFailedStart(HeldStart::Stalled),
    )
    .await;
}
