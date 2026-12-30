//! What an ACP Provider asks the user through `elicitation/create`, end to end against a scripted
//! ACP Provider run as a real subprocess: form mapping, companion `_other` folding, typed Answer
//! encoding, validation retry, Decline, unadvertised-mode refusal, interrupt cancellation,
//! `$/cancel_request` withdrawal, and unattended Errand behavior.

use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    fake_provider::{Fake, Rule, Script},
    tests::{
        DEADLINE, Opened, Workspace, assert_nothing_settles, end_turn, next_event, open, runtime,
        turn,
    },
    wire::{INVALID_PARAMS, METHOD_NOT_FOUND},
};
use crate::{
    protocol::{Answer, QuestionAnswer, Questionnaire, QuestionnaireId, QuestionnaireSubmission},
    provider::{ProviderErrand, ProviderEvent, ProviderRuntime},
};

fn elicit(id: Value, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "elicitation/create",
        "params": params
    })
}

fn color_form() -> Value {
    json!({
        "sessionId": "acp-session",
        "toolCallId": "call-1",
        "mode": "form",
        "message": "The agent has a question.",
        "requestedSchema": {
            "type": "object",
            "properties": {
                "q1": {
                    "type": "string",
                    "title": "Favorite color?",
                    "oneOf": [
                        { "const": "1", "title": "(Recommended) Red" },
                        { "const": "2", "title": "Blue" }
                    ]
                },
                "q1_other": {
                    "type": "string",
                    "title": "Other",
                    "description": "Optional free-form answer to: Favorite color?"
                }
            }
        }
    })
}

async fn next_questionnaire(opened: &mut Opened) -> Questionnaire {
    loop {
        match next_event(&mut opened.events)
            .await
            .expect("a Questionnaire is raised before the stream ends")
            .expect("a Questionnaire is raised without losing the Session")
        {
            ProviderEvent::QuestionnaireRequested { questionnaire } => return questionnaire,
            event @ (ProviderEvent::TurnCompleted
            | ProviderEvent::TurnFailed { .. }
            | ProviderEvent::TurnInterrupted) => panic!("the Turn settled first: {event:?}"),
            _ => {}
        }
    }
}

async fn next_withdrawn(opened: &mut Opened) -> QuestionnaireId {
    loop {
        match next_event(&mut opened.events)
            .await
            .expect("a withdrawal arrives before the stream ends")
            .expect("a withdrawal arrives without losing the Session")
        {
            ProviderEvent::QuestionnaireWithdrawn { id } => return id,
            event @ (ProviderEvent::TurnCompleted
            | ProviderEvent::TurnFailed { .. }
            | ProviderEvent::TurnInterrupted) => panic!("the Turn settled first: {event:?}"),
            _ => {}
        }
    }
}

async fn settle(opened: &mut Opened) -> ProviderEvent {
    loop {
        if let event @ (ProviderEvent::TurnCompleted
        | ProviderEvent::TurnFailed { .. }
        | ProviderEvent::TurnInterrupted) =
            next_event(&mut opened.events).await.unwrap().unwrap()
        {
            return event;
        }
    }
}

async fn reply_to(fake: &Fake, id: Value) -> Value {
    fake.wait_for("Shaman's elicitation reply", |line| {
        line["id"] == id && line.get("method").is_none()
    })
    .await
}

#[tokio::test]
async fn form_elicitation_surfaces_as_questionnaire_and_accept_answers_with_typed_content() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").once().hold().send(elicit(
            json!("elicit-1"),
            json!({
                "sessionId": "acp-session",
                "mode": "form",
                "message": "Deploy settings",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "env": {
                            "type": "string",
                            "title": "Environment",
                            "enum": ["staging", "prod"]
                        },
                        "ports": {
                            "type": "integer",
                            "title": "Port",
                            "minimum": 1024
                        },
                        "dryRun": {
                            "type": "boolean",
                            "title": "Dry run?"
                        }
                    },
                    "required": ["env", "ports", "dryRun"]
                }
            }),
        )))
        .rule(Rule::on_reply("elicit-1").answer_held("session/prompt", end_turn()));

    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Deploy.")).await.unwrap();

    let questionnaire = next_questionnaire(&mut opened).await;
    assert_eq!(questionnaire.questions.len(), 3);
    assert!(
        fake.logged()
            .iter()
            .all(|line| line["id"] != "elicit-1" || line.get("method").is_some()),
        "nothing answers before the user submits"
    );

    timeout(
        DEADLINE,
        opened.session.submit_questionnaire(
            questionnaire.id,
            QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![
                        QuestionAnswer::Selected {
                            choices: vec!["staging".to_owned()],
                        },
                        QuestionAnswer::Freeform {
                            text: "8080".to_owned(),
                        },
                        QuestionAnswer::Selected {
                            choices: vec!["false".to_owned()],
                        },
                    ],
                },
            },
        ),
    )
    .await
    .unwrap()
    .expect("Questionnaire answer is delivered");

    let reply = reply_to(&fake, json!("elicit-1")).await;
    assert_eq!(
        reply["result"],
        json!({
            "action": "accept",
            "content": { "env": "staging", "ports": 8080, "dryRun": false }
        })
    );
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    opened.session.shutdown().await.expect("the Session stops");
}

/// The Provider may end its Turn the moment it is answered, ahead of Shaman recording that it was.
#[tokio::test]
async fn a_turn_ends_only_once_the_answer_that_ended_it_is_recorded() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .once()
                .hold()
                .send(elicit(json!("elicit-1"), color_form())),
        )
        .rule(Rule::on_reply("elicit-1").answer_held("session/prompt", end_turn()));
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Ask.")).await.unwrap();
    let questionnaire = next_questionnaire(&mut opened).await;

    let delivery = opened
        .session
        .submit_questionnaire(questionnaire.id, QuestionnaireSubmission::Decline)
        .await
        .expect("the Questionnaire is declined");
    reply_to(&fake, json!("elicit-1")).await;
    assert_nothing_settles(&mut opened).await;

    drop(delivery);
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn companion_other_field_accepts_freeform_answer_without_choice() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .once()
                .hold()
                .send(elicit(json!("1"), color_form())),
        )
        .rule(Rule::on_reply("1").answer_held("session/prompt", end_turn()));

    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Ask me.")).await.unwrap();

    let questionnaire = next_questionnaire(&mut opened).await;
    assert_eq!(questionnaire.questions.len(), 1);
    assert_eq!(questionnaire.questions[0].text, "Favorite color?");
    assert!(questionnaire.questions[0].freeform);
    assert!(questionnaire.questions[0].choices[0].recommended);

    timeout(
        DEADLINE,
        opened.session.submit_questionnaire(
            questionnaire.id,
            QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![QuestionAnswer::Freeform {
                        text: "Green".to_owned(),
                    }],
                },
            },
        ),
    )
    .await
    .unwrap()
    .expect("freeform answer is delivered");

    let reply = reply_to(&fake, json!("1")).await;
    assert_eq!(
        reply["result"],
        json!({ "action": "accept", "content": { "q1_other": "Green" } })
    );
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn declining_a_questionnaire_answers_decline_and_lets_the_turn_continue() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .once()
                .hold()
                .send(elicit(json!("elicit-decline"), color_form())),
        )
        .rule(Rule::on_reply("elicit-decline").answer_held("session/prompt", end_turn()));

    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Ask me.")).await.unwrap();

    let questionnaire = next_questionnaire(&mut opened).await;
    timeout(
        DEADLINE,
        opened
            .session
            .submit_questionnaire(questionnaire.id, QuestionnaireSubmission::Decline),
    )
    .await
    .unwrap()
    .expect("decline is delivered");

    let reply = reply_to(&fake, json!("elicit-decline")).await;
    assert_eq!(reply["result"], json!({ "action": "decline" }));
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn validation_failure_rejects_and_keeps_questionnaire_live_for_retry() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(Rule::on("session/prompt").once().hold().send(elicit(
            json!("elicit-retry"),
            json!({
                "sessionId": "acp-session",
                "mode": "form",
                "message": "Pick a port",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "port": { "type": "integer", "minimum": 1024 }
                    },
                    "required": ["port"]
                }
            }),
        )))
        .rule(Rule::on_reply("elicit-retry").answer_held("session/prompt", end_turn()));

    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Port?")).await.unwrap();

    let questionnaire = next_questionnaire(&mut opened).await;
    let error = opened
        .session
        .submit_questionnaire(
            questionnaire.id,
            QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![QuestionAnswer::Freeform {
                        text: "abc".to_owned(),
                    }],
                },
            },
        )
        .await
        .expect_err("non-integer is rejected");
    assert!(error.is_questionnaire_rejected(), "{error}");

    opened
        .session
        .submit_questionnaire(
            questionnaire.id,
            QuestionnaireSubmission::Answer {
                answer: Answer {
                    questions: vec![QuestionAnswer::Freeform {
                        text: "3000".to_owned(),
                    }],
                },
            },
        )
        .await
        .expect("retry succeeds");

    let reply = reply_to(&fake, json!("elicit-retry")).await;
    assert_eq!(
        reply["result"],
        json!({ "action": "accept", "content": { "port": 3000 } })
    );
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn unadvertised_url_mode_is_refused_invalid_params_without_ending_the_session() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(
        Rule::on("session/prompt")
            .send(elicit(
                json!("url-1"),
                json!({
                    "sessionId": "acp-session",
                    "mode": "url",
                    "elicitationId": "oauth-1",
                    "url": "https://example.com/auth",
                    "message": "Authorize"
                }),
            ))
            .result(end_turn()),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();

    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    let reply = reply_to(&fake, json!("url-1")).await;
    assert_eq!(reply["error"]["code"], INVALID_PARAMS, "{reply}");
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn unknown_property_type_answers_cancel_without_raising_a_questionnaire() {
    let fake = Fake::new();
    let script = Script::acp(json!({})).rule(
        Rule::on("session/prompt")
            .send(elicit(
                json!("custom-1"),
                json!({
                    "sessionId": "acp-session",
                    "mode": "form",
                    "message": "Custom control",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "widget": { "type": "_custom_slider" }
                        }
                    }
                }),
            ))
            .result(end_turn()),
    );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Go.")).await.unwrap();

    loop {
        match next_event(&mut opened.events).await.unwrap().unwrap() {
            ProviderEvent::QuestionnaireRequested { .. } => {
                panic!("unknown property type must not be rendered as a Questionnaire");
            }
            ProviderEvent::TurnCompleted => break,
            _ => {}
        }
    }
    let reply = reply_to(&fake, json!("custom-1")).await;
    assert_eq!(reply["result"], json!({ "action": "cancel" }));
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn interrupting_a_turn_answers_pending_elicitation_cancel() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .once()
                .hold()
                .send(elicit(json!("elicit-int"), color_form())),
        )
        .rule(
            Rule::on("session/cancel")
                .answer_held("session/prompt", json!({ "stopReason": "cancelled" })),
        );
    let runtime = runtime(&fake, &script).with_interrupt_timeout(DEADLINE);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Ask.")).await.unwrap();

    let _questionnaire = next_questionnaire(&mut opened).await;
    opened.session.interrupt_turn().await.unwrap();

    let reply = reply_to(&fake, json!("elicit-int")).await;
    assert_eq!(reply["result"], json!({ "action": "cancel" }));
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnInterrupted);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn agent_cancel_request_answers_cancel_and_withdraws_the_questionnaire() {
    let fake = Fake::new();
    let script = Script::acp(json!({ "loadSession": true }))
        .rule(
            Rule::on("session/prompt")
                .once()
                .hold()
                .send(elicit(json!("elicit-wd"), color_form()))
                .send(super::tests::permission_request("perm-trigger")),
        )
        .rule(
            Rule::on_reply("perm-trigger")
                .send(json!({
                    "jsonrpc": "2.0",
                    "method": "$/cancel_request",
                    "params": { "requestId": "elicit-wd" }
                }))
                .answer_held("session/prompt", end_turn()),
        );
    let runtime = runtime(&fake, &script);
    let mut opened = open(&runtime, Workspace::new().request(None)).await;
    opened.session.start_turn(turn("Ask.")).await.unwrap();

    let questionnaire = next_questionnaire(&mut opened).await;
    let approval = loop {
        if let ProviderEvent::ApprovalRequested { approval, .. } =
            next_event(&mut opened.events).await.unwrap().unwrap()
        {
            break approval;
        }
    };
    opened
        .session
        .submit_decision(approval.id, crate::protocol::Decision::Accept)
        .await
        .unwrap()
        .finish()
        .await
        .unwrap();

    let withdrawn = next_withdrawn(&mut opened).await;
    assert_eq!(withdrawn, questionnaire.id);

    let reply = reply_to(&fake, json!("elicit-wd")).await;
    assert_eq!(reply["result"], json!({ "action": "cancel" }));
    assert_eq!(settle(&mut opened).await, ProviderEvent::TurnCompleted);
    opened.session.shutdown().await.expect("the Session stops");
}

#[tokio::test]
async fn errand_omits_elicitation_capability_and_refuses_not_found_if_asked_anyway() {
    let fake = Fake::new();
    let script = Script::acp(json!({}))
        .rule(
            Rule::on("session/prompt")
                .once()
                .hold()
                .send(elicit(json!("errand-ask"), color_form())),
        )
        .rule(
            Rule::on_reply("errand-ask")
                .send(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "acp-session",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "{\"ok\": true}" }
                        }
                    }
                }))
                .answer_held("session/prompt", end_turn()),
        );
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();
    let errand = ProviderErrand {
        execution_directory: workspace.path().to_owned(),
        selection: super::default_selection(&crate::protocol::ProviderId::new("fake-acp")),
        prompt: "Return ok.".to_owned(),
        schema: json!({ "type": "object", "properties": { "ok": { "type": "boolean" } } }),
    };

    let answer = timeout(DEADLINE, runtime.run_errand(errand))
        .await
        .expect("Errand finishes in time")
        .expect("Errand succeeds");
    assert_eq!(answer.reply, json!({ "ok": true }));

    let initialize = &fake.received("initialize")[0];
    assert!(
        initialize["params"]["clientCapabilities"]
            .get("elicitation")
            .is_none(),
        "Errand handshake omits elicitation: {initialize}"
    );
    let reply = reply_to(&fake, json!("errand-ask")).await;
    assert_eq!(reply["error"]["code"], METHOD_NOT_FOUND, "{reply}");
}
