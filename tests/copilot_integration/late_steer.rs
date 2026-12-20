//! A steer Copilot accepts as its Turn ends (#813, #839). Copilot never refuses a steer: one that
//! reaches it from its loop's final message on is taken up only after the loop has reported idle,
//! in a run of its own. These hold Copilot's idle back behind a gate the test opens once the steer
//! has reached Copilot, as the probe did, which is the order of the race made wide enough to hit
//! every time: Copilot has stopped, and Shaman has not yet heard.

use crate::copilot_integration::support::{
    LiveTurn, ScriptedCopilot, abort_arm, agent_messages, conversation_arms,
};
use crate::support::PROGRESS_DEADLINE;
use shaman::{
    protocol::{
        Activity, AdmitPromptRequest, InitialPrompt, MessageRole, PromptDelivery, PromptId,
        PromptStatus, SessionSnapshot, SessionStatus, TurnStatus,
    },
    provider::CopilotRuntime,
};
use tokio::time::{Duration, timeout};

/// What Copilot does with a `session.send`, as the probe saw CLI 1.0.117 do it. A Prompt is taken
/// up at once and answered `ALPHA`, and its loop's idle is held until the test releases it; once
/// the idle is out Copilot writes a reading of its context, [`IDLE_READ`] tokens, which a test
/// waits on to know Shaman has read that idle. A steer, sent `immediate`, is accepted under its
/// own id and taken up only once that idle is out, in a run of its own that answers `BRAVO`. Where
/// the steer carries:
///
/// - `ANSWER-LATE`, the answer to its send is written only behind the held idle, as the probe's
///   shim held it back with the idle;
/// - `HOLD-THE-RUN`, the run waits behind the `run` gate;
/// - `ASK-A-COMMAND`, the run asks permission to run a command, and answers nothing;
/// - `BLOCK-BY-POLICY`, a hook of the user's blocks it: Copilot warns that policy blocked the
///   message, names it, writes no `user.message` and runs nothing for it, and then goes idle.
///
/// Every later Prompt is answered `CHARLIE` at once.
const SEND: &str = r#"    *'"method":"session.send"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      case "$body" in
        *'"mode":"immediate"'*)
          case "$body" in *HOLD-THE-RUN*) : > "$COPILOT_FIXTURE_LOG.steer-held" ;; esac
          case "$body" in *ASK-A-COMMAND*) : > "$COPILOT_FIXTURE_LOG.steer-asks" ;; esac
          case "$body" in *BLOCK-BY-POLICY*) : > "$COPILOT_FIXTURE_LOG.steer-blocked" ;; esac
          case "$body" in
            *ANSWER-LATE*) printf '%s' "$id" > "$COPILOT_FIXTURE_LOG.steer-unanswered" ;;
            *) reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"messageId":"steer-message"}}' ;;
          esac
          : > "$COPILOT_FIXTURE_LOG.steered"
          ;;
        *)
          sends=$(( ${sends:-0} + 1 ))
          reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"messageId":"prompt-'"$sends"'"}}'
          event "prompt-$sends" user.message '{"content":"","messageId":"prompt-'"$sends"'","delivery":"idle"}'
          if [ "$sends" -eq 1 ]; then
            event alpha assistant.message '{"messageId":"m-alpha","content":"ALPHA"}'
            (
              wait_for "$COPILOT_FIXTURE_RELEASE"
              event alpha-idle assistant.idle '{}'
              event alpha-session-idle session.idle '{}'
              reply '{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"'"$sid"'","event":{"id":"idle-read","timestamp":"2026-01-01T00:00:00Z","ephemeral":true,"type":"session.usage_info","data":{"currentTokens":__IDLE_READ__,"tokenLimit":200000,"messagesLength":3}}}}'
              if [ -e "$COPILOT_FIXTURE_LOG.steered" ]; then
                if [ -e "$COPILOT_FIXTURE_LOG.steer-unanswered" ]; then
                  reply '{"jsonrpc":"2.0","id":'"$(cat "$COPILOT_FIXTURE_LOG.steer-unanswered")"',"result":{"messageId":"steer-message"}}'
                fi
                if [ -e "$COPILOT_FIXTURE_LOG.steer-held" ]; then
                  wait_for "$COPILOT_FIXTURE_RELEASE-run"
                fi
                if [ -e "$COPILOT_FIXTURE_LOG.steer-blocked" ]; then
                  event steer-blocked session.warning '{"warningType":"policy_blocked","message":"A hook blocked this prompt","originatingMessageId":"steer-message"}'
                  event steer-blocked-idle session.idle '{}'
                  exit 0
                fi
                event steer-taken user.message '{"content":"","messageId":"steer-message","delivery":"idle"}'
                if [ -e "$COPILOT_FIXTURE_LOG.steer-asks" ]; then
                  event steer-asks permission.requested '{"requestId":"steer-command","permissionRequest":{"kind":"shell","fullCommandText":"touch made-by-the-steer","intention":"Make the file the steer asked for","commands":[{"identifier":"touch","readOnly":false}]}}'
                else
                  event bravo assistant.message '{"messageId":"m-bravo","content":"BRAVO"}'
                  event bravo-idle assistant.idle '{}'
                  event bravo-session-idle session.idle '{}'
                fi
              fi
            ) &
          else
            event "m$sends" assistant.message '{"messageId":"m'"$sends"'","content":"CHARLIE"}'
            event "i$sends" assistant.idle '{}'
            event "s$sends" session.idle '{}'
          fi
          ;;
      esac
      ;;
"#;

/// The context Copilot reports right after the idle it was held on, so a test can tell Shaman has
/// read that idle: the timeline is read in the order Copilot writes it.
const IDLE_READ: u64 = 4_321;

fn copilot() -> ScriptedCopilot {
    ScriptedCopilot::new(&format!(
        "{}{}{}",
        conversation_arms(),
        SEND.replace("__IDLE_READ__", &IDLE_READ.to_string()),
        abort_arm(
            "      event aborted-idle assistant.idle '{\"aborted\":true}'\n      event aborted-session-idle session.idle '{\"aborted\":true}'\n"
        ),
    ))
}

/// The steer `text`, admitted into `live`'s running Turn once its answer shows.
async fn steer_late(live: &mut LiveTurn, text: &str) -> PromptId {
    live.wait_for("Copilot answers the Prompt", |snapshot| {
        agent_messages(snapshot)
            .iter()
            .any(|message| message.content == "ALPHA")
    })
    .await;
    live.client
        .admit_prompt(
            live.session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: text.to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Steer,
            },
        )
        .await
        .expect("steer the running Turn")
        .id
}

/// The Session once Copilot has answered the send of the steer `steer`.
async fn accepted(live: &mut LiveTurn, steer: PromptId) -> SessionSnapshot {
    live.wait_for("Copilot accepts the steer", |snapshot| {
        snapshot
            .prompts
            .iter()
            .any(|prompt| prompt.id == steer && prompt.status == PromptStatus::Delivered)
    })
    .await
}

/// Waits until the steer has reached `copilot`, whose answer to it may still be to come.
async fn reached(copilot: &ScriptedCopilot) {
    let mut steered = copilot.log().as_os_str().to_owned();
    steered.push(".steered");
    let steered = std::path::PathBuf::from(steered);
    timeout(PROGRESS_DEADLINE, async {
        while !steered.exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the steer reaches Copilot");
}

/// The Session once Shaman has read the idle Copilot was held on.
async fn idle_read(live: &mut LiveTurn) -> SessionSnapshot {
    live.wait_for("Shaman reads the loop's idle", |snapshot| {
        snapshot
            .session
            .context_fill
            .is_some_and(|fill| fill.occupied_tokens == IDLE_READ)
    })
    .await
}

/// Holds that `settled`, read once `live`'s Turn settled, shows the run Copilot began for the
/// steer `steer_text` in the Turn the steer joined, and that Turn alone.
fn answered_in_the_turn_it_joined(live: &LiveTurn, settled: &SessionSnapshot, steer_text: &str) {
    assert_eq!(
        settled.turns.len(),
        1,
        "the steer's run is no Turn of its own"
    );
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    assert_eq!(settled.session.status, SessionStatus::Idle);
    let answers = agent_messages(settled);
    assert_eq!(
        answers
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["ALPHA", "BRAVO"],
        "the run Copilot began for the steer is shown, in the Turn the steer joined"
    );
    assert!(
        answers
            .iter()
            .all(|message| message.turn_id == live.turn_id),
        "{answers:?}"
    );
    let asked = settled
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::User)
        .map(|message| (message.content.as_str(), message.turn_id))
        .collect::<Vec<_>>();
    assert_eq!(
        asked,
        [("Say ALPHA", live.turn_id), (steer_text, live.turn_id)]
    );
}

#[tokio::test]
async fn a_steer_copilot_takes_up_after_its_loop_went_idle_is_answered_in_the_turn_it_joined() {
    let copilot = copilot();
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-late-steer",
        "Say ALPHA",
    )
    .await;
    let steer = steer_late(&mut live, "Now say BRAVO").await;
    let accepted = accepted(&mut live, steer).await;
    assert_eq!(accepted.turns[0].status, TurnStatus::Active);

    // Copilot's loop has stopped with the steer accepted and not taken up; only now does Shaman
    // hear its idle.
    copilot.release();
    let settled = live
        .wait_for("the steer's run settles the Turn it joined", |snapshot| {
            snapshot.turns[0].status != TurnStatus::Active
        })
        .await;
    answered_in_the_turn_it_joined(&live, &settled, "Now say BRAVO");

    // The next Prompt begins a Turn of its own, and nothing of the steer's run lands there.
    live.client
        .admit_prompt(
            live.session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Say CHARLIE".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Queue,
            },
        )
        .await
        .expect("send the next Prompt");
    let next = live
        .wait_for("the next Turn settles", |snapshot| {
            snapshot
                .turns
                .get(1)
                .is_some_and(|turn| turn.status != TurnStatus::Active)
        })
        .await;
    assert_eq!(next.turns[1].status, TurnStatus::Completed);
    assert_eq!(
        agent_messages(&next)
            .iter()
            .filter(|message| message.turn_id == next.turns[1].id)
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["CHARLIE"]
    );
    live.shutdown().await;
}

#[tokio::test]
async fn a_late_steer_whose_answer_copilot_writes_behind_the_idle_is_answered_in_the_turn_it_joined()
 {
    let copilot = copilot();
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-late-steer-answered-late",
        "Say ALPHA",
    )
    .await;
    let text = "Now say BRAVO ANSWER-LATE";
    let steer = steer_late(&mut live, text).await;
    reached(&copilot).await;

    // Copilot writes the answer to the steer's send only behind the idle, as the probe's shim held
    // it. The answer reaches the projection from the Provider's actor and the idle from the
    // timeline, so which Shaman reads first is not fixed here: the unit test
    // `an_idle_read_before_a_steers_send_is_answered_does_not_settle_the_turn` holds the order
    // where the idle comes first.
    copilot.release();
    let settled = live
        .wait_for("the steer's run settles the Turn it joined", |snapshot| {
            snapshot.turns[0].status != TurnStatus::Active
        })
        .await;
    answered_in_the_turn_it_joined(&live, &settled, text);
    assert!(
        settled
            .prompts
            .iter()
            .any(|prompt| prompt.id == steer && prompt.status == PromptStatus::Delivered),
        "{:?}",
        settled.prompts
    );
    live.shutdown().await;
}

#[tokio::test]
async fn an_interrupt_settles_a_turn_held_for_a_steer_copilot_has_not_taken_up() {
    let copilot = copilot();
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-late-steer-interrupted",
        "Say ALPHA",
    )
    .await;
    let steer = steer_late(&mut live, "Now say BRAVO HOLD-THE-RUN").await;
    accepted(&mut live, steer).await;

    copilot.release();
    let held = idle_read(&mut live).await;
    assert_eq!(
        held.turns[0].status,
        TurnStatus::Active,
        "the loop's idle is read, and the Turn waits on the steer's run"
    );
    live.client
        .interrupt_session(live.session_id)
        .await
        .expect("Copilot acknowledges the interrupt");
    let interrupted = live
        .wait_for("the interrupted Turn settles", |snapshot| {
            snapshot.turns[0].status != TurnStatus::Active
        })
        .await;

    assert_eq!(interrupted.turns[0].status, TurnStatus::Interrupted);
    assert_eq!(interrupted.session.status, SessionStatus::Idle);
    assert_eq!(
        agent_messages(&interrupted)
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["ALPHA"]
    );
    assert!(
        copilot
            .requests()
            .iter()
            .any(|request| request["method"] == "session.abort"),
        "the loop Copilot was to run the steer in is aborted, not taken for stopped"
    );
    live.shutdown().await;
}

#[tokio::test]
async fn a_command_a_late_steers_run_asks_to_run_is_offered_in_the_turn_it_joined() {
    let copilot = copilot();
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-late-steer-asks",
        "Say ALPHA",
    )
    .await;
    let steer = steer_late(&mut live, "Now make the file ASK-A-COMMAND").await;
    accepted(&mut live, steer).await;

    copilot.release();
    let asked = live
        .wait_for("the steer's run asks to run its command", |snapshot| {
            snapshot.pending_approvals.len() == 1
        })
        .await;
    assert_eq!(asked.turns.len(), 1);
    assert_eq!(asked.turns[0].status, TurnStatus::Active);
    assert!(
        asked.activities.iter().any(|activity| matches!(
            activity,
            Activity::Approval { turn_id, approval, .. }
                if *turn_id == live.turn_id
                    && approval.reason.as_deref() == Some("Make the file the steer asked for")
        )),
        "the Approval is offered in the Turn the steer joined: {:?}",
        asked.activities
    );

    live.client
        .interrupt_session(live.session_id)
        .await
        .expect("Copilot acknowledges the interrupt");
    let interrupted = live
        .wait_for("the interrupted Turn settles", |snapshot| {
            snapshot.turns[0].status != TurnStatus::Active
        })
        .await;
    assert_eq!(interrupted.turns[0].status, TurnStatus::Interrupted);
    assert_eq!(interrupted.session.status, SessionStatus::Idle);
    live.shutdown().await;
}

#[tokio::test]
async fn a_late_steer_a_policy_blocked_leaves_the_turn_it_joined_to_settle() {
    let copilot = copilot();
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-late-steer-blocked",
        "Say ALPHA",
    )
    .await;
    let steer = steer_late(&mut live, "Now say BRAVO BLOCK-BY-POLICY").await;
    accepted(&mut live, steer).await;

    copilot.release();
    let settled = live
        .wait_for(
            "the Turn settles on the idle after Copilot blocked the steer",
            |snapshot| snapshot.turns[0].status != TurnStatus::Active,
        )
        .await;
    assert_eq!(settled.turns.len(), 1);
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    assert_eq!(settled.session.status, SessionStatus::Idle);
    assert_eq!(
        agent_messages(&settled)
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>(),
        ["ALPHA"]
    );
    // Copilot says it blocked the steer only after answering its send, by which time the Provider
    // has told the Session it took the steer, and nothing carries the block back: the steer stands
    // as one the Turn took, as it did before Shaman waited on it (#902).
    let blocked = settled
        .prompts
        .iter()
        .find(|prompt| prompt.id == steer)
        .expect("the steer is in the Session");
    assert_eq!(blocked.status, PromptStatus::Delivered);
    assert_eq!(
        blocked.taken.as_ref().map(|taken| taken.turn_id),
        Some(live.turn_id)
    );
    live.shutdown().await;
}
