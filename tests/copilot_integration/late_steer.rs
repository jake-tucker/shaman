//! A steer Copilot accepts as its Turn ends (#813, #839). Copilot never refuses a steer: one that
//! reaches it from its loop's final message on is taken up only after the loop has reported idle,
//! in a run of its own. These hold Copilot's idle back behind a gate the test opens once Copilot
//! has accepted the steer, as the probe did, which is the order of the race made wide enough to
//! hit every time: Copilot has stopped, and Shaman has not yet heard.

use crate::copilot_integration::support::{
    LiveTurn, ScriptedCopilot, abort_arm, agent_messages, conversation_arms,
};
use shaman::{
    protocol::{
        AdmitPromptRequest, InitialPrompt, MessageRole, PromptDelivery, PromptId, PromptStatus,
        SessionSnapshot, SessionStatus, TurnStatus,
    },
    provider::CopilotRuntime,
};

/// What Copilot does with a `session.send`, as the probe saw CLI 1.0.117 do it. A Prompt is taken
/// up at once and answered `ALPHA`, and its loop's idle is held until the test releases it. A
/// steer, sent `immediate`, is accepted under its own id and taken up only once that idle is out,
/// in a run of its own that answers `BRAVO`, held behind the `run` gate where the steer carries
/// `HOLD-THE-RUN`. Every later Prompt is answered at once.
const SEND: &str = r#"    *'"method":"session.send"'*)
      sid=$(printf '%s' "$body" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      case "$body" in
        *'"mode":"immediate"'*)
          reply '{"jsonrpc":"2.0","id":'"$id"',"result":{"messageId":"steer-message"}}'
          case "$body" in
            *HOLD-THE-RUN*) printf held > "$COPILOT_FIXTURE_LOG.steered" ;;
            *) printf run > "$COPILOT_FIXTURE_LOG.steered" ;;
          esac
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
              if [ -e "$COPILOT_FIXTURE_LOG.steered" ]; then
                if grep -q held "$COPILOT_FIXTURE_LOG.steered"; then
                  wait_for "$COPILOT_FIXTURE_RELEASE-run"
                fi
                event steer-taken user.message '{"content":"","messageId":"steer-message","delivery":"idle"}'
                event bravo assistant.message '{"messageId":"m-bravo","content":"BRAVO"}'
                event bravo-idle assistant.idle '{}'
                event bravo-session-idle session.idle '{}'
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

fn copilot() -> ScriptedCopilot {
    ScriptedCopilot::new(&format!(
        "{}{}{}",
        conversation_arms(),
        SEND,
        abort_arm(
            "      event aborted-idle assistant.idle '{\"aborted\":true}'\n      event aborted-session-idle session.idle '{\"aborted\":true}'\n"
        ),
    ))
}

/// The steer `text`, admitted into `live`'s running Turn once its answer shows, and the Session
/// once Copilot has accepted it.
async fn steered_late(live: &mut LiveTurn, text: &str) -> (PromptId, SessionSnapshot) {
    live.wait_for("Copilot answers the Prompt", |snapshot| {
        agent_messages(snapshot)
            .iter()
            .any(|message| message.content == "ALPHA")
    })
    .await;
    let steer = live
        .client
        .admit_prompt(
            live.session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: text.to_owned(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                delivery: PromptDelivery::Steer,
            },
        )
        .await
        .expect("steer the running Turn");
    let accepted = live
        .wait_for("Copilot accepts the steer", |snapshot| {
            snapshot
                .prompts
                .iter()
                .any(|prompt| prompt.id == steer.id && prompt.status == PromptStatus::Delivered)
        })
        .await;
    (steer.id, accepted)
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
    let (_, accepted) = steered_late(&mut live, "Now say BRAVO").await;
    assert_eq!(accepted.turns[0].status, TurnStatus::Active);

    // Copilot's loop has stopped with the steer accepted and not taken up; only now does Shaman
    // hear its idle.
    copilot.release();
    let settled = live
        .wait_for("the steer's run settles the Turn it joined", |snapshot| {
            snapshot.turns[0].status != TurnStatus::Active
        })
        .await;

    assert_eq!(
        settled.turns.len(),
        1,
        "the steer's run is no Turn of its own"
    );
    assert_eq!(settled.turns[0].status, TurnStatus::Completed);
    assert_eq!(settled.session.status, SessionStatus::Idle);
    let answers = agent_messages(&settled);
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
        [("Say ALPHA", live.turn_id), ("Now say BRAVO", live.turn_id)]
    );

    // The next Prompt begins a Turn of its own, and nothing of the steer's run lands there.
    live.client
        .admit_prompt(
            live.session_id,
            AdmitPromptRequest {
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Say CHARLIE".to_owned(),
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
async fn an_interrupt_settles_a_turn_held_for_a_steer_copilot_has_not_taken_up() {
    let copilot = copilot();
    let mut live = LiveTurn::start(
        CopilotRuntime::new(copilot.executable()),
        "copilot-late-steer-interrupted",
        "Say ALPHA",
    )
    .await;
    steered_late(&mut live, "Now say BRAVO HOLD-THE-RUN").await;

    // The loop's idle is out and the steer's run has not begun: the Turn waits on it.
    copilot.release();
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
        "the loop Copilot was to run the steer in is aborted"
    );
    live.shutdown().await;
}
