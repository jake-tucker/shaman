//! Errands on an ACP Provider (ADR 0011, ADR 0057): each on a process and session of its own,
//! against a scripted ACP Provider run as a real subprocess.

use std::time::Instant;

use serde_json::{Value, json};
use tokio::time::{Duration, timeout};

use super::{
    AcpRuntime,
    fake_provider::{Fake, Rule, Script},
    tests::{DEADLINE, SHORT, Workspace, message_chunk, permission_request, runtime, update},
};
use crate::{
    pricing::PricingSource,
    protocol::{
        AgentSelection, Cost, CostBasis, ModelId, ModelOptionChoiceId, ModelOptionId,
        ModelOptionSelection, ModelOptionValue, ProviderId, Usage,
    },
    provider::{ErrandAnswer, ErrandCost, ErrandFailed, ProviderErrand, ProviderRuntime},
};

fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
    json!({
        "id": id, "name": id, "category": category, "type": "select", "currentValue": current,
        "options": values.iter().map(|value| json!({ "value": value })).collect::<Vec<_>>(),
    })
}

/// What the fake's session offers, its effort at `effort`.
fn offering(effort: &str) -> Value {
    json!([
        select("model", "model", "pro", &["pro", "flash"]),
        select("thinking", "thought_level", effort, &["low", "high"]),
        select("mode", "mode", "default", &["default", "yolo"]),
    ])
}

/// A Provider whose session offers efforts and modes, answering each prompt with `prompt`.
fn provider_answering(capabilities: Value, prompt: Rule) -> Script {
    Script::acp(capabilities)
        .rule(prompt)
        .rule(
            Rule::on("session/set_config_option")
                .result(json!({ "configOptions": offering("low") })),
        )
        .rule(Rule::on("session/new").result(json!({
            "sessionId": "acp-session",
            "configOptions": offering("high"),
        })))
}

fn choosing(id: &str, choice: &str) -> ModelOptionSelection {
    ModelOptionSelection {
        id: ModelOptionId::new(id),
        value: ModelOptionValue::Select {
            choice: ModelOptionChoiceId::new(choice),
        },
    }
}

fn errand(workspace: &Workspace) -> ProviderErrand {
    ProviderErrand {
        prompt: "Name this session.".to_owned(),
        schema: json!({ "type": "object", "properties": { "title": { "type": "string" } } }),
        selection: AgentSelection {
            provider: ProviderId::new("fake-acp"),
            model: ModelId::new("pro"),
            // As the Errand runner hands it over, naming no option only the user chooses.
            options: vec![choosing("thinking", "low")],
        },
        execution_directory: workspace.path(),
    }
}

async fn run(runtime: &AcpRuntime, errand: ProviderErrand) -> Result<ErrandAnswer, ErrandFailed> {
    timeout(DEADLINE, runtime.run_errand(errand))
        .await
        .expect("the Errand ends in time")
}

fn cost_update(amount: f64, currency: &str) -> Value {
    update(json!({
        "sessionUpdate": "usage_update", "used": 10, "size": 100,
        "cost": { "amount": amount, "currency": currency }
    }))
}

#[tokio::test]
async fn an_errand_runs_on_a_fresh_isolated_session_and_answers_the_json_its_last_message_carries()
{
    let fake = Fake::new();
    let script = provider_answering(
        json!({ "sessionCapabilities": { "delete": {}, "close": {} } }),
        Rule::on("session/prompt")
            .send(message_chunk("Thinking about it."))
            .send(update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "answer",
                "content": { "type": "text", "text": "Sure! {\"title\": " }
            })))
            .send(update(json!({
                "sessionUpdate": "agent_message_chunk",
                "messageId": "answer",
                "content": { "type": "text", "text": "\"Fix the seam\"} Hope that helps." }
            })))
            .send(cost_update(0.01, "USD"))
            .send(cost_update(0.25, "USD"))
            .result(json!({
                "stopReason": "end_turn",
                "usage": { "inputTokens": 120, "outputTokens": 30, "cachedReadTokens": 20 }
            })),
    );
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();

    let answer = run(&runtime, errand(&workspace))
        .await
        .expect("the Errand answers");

    assert_eq!(answer.reply, json!({ "title": "Fix the seam" }));
    assert_eq!(
        answer.consumption.usage,
        Some(Usage {
            fresh_input_tokens: Some(100),
            cache_read_tokens: Some(20),
            cache_write_tokens: None,
            output_tokens: Some(30),
            reasoning_tokens: None,
            native_meter: None,
        })
    );
    assert_eq!(
        answer.consumption.cost,
        Some(ErrandCost::reported(Cost::from_usd(0.25).unwrap())),
        "the session's last reported cost is the Errand's"
    );

    let launches = fake.launches();
    assert_eq!(launches.len(), 1, "one process of its own");
    assert_eq!(
        crate::paths::canonical(launches[0]["cwd"].as_str().unwrap()).unwrap(),
        workspace.path()
    );
    assert_eq!(
        fake.received("session/new")[0]["params"],
        json!({ "cwd": workspace.cwd(), "mcpServers": [] }),
        "no MCP server, so no Broker"
    );
    let sets = fake
        .received("session/set_config_option")
        .into_iter()
        .map(|line| {
            (
                line["params"]["configId"].clone(),
                line["params"]["value"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        sets,
        [(json!("thinking"), json!("low"))],
        "the Selection applies"
    );
    let prompt = &fake.received("session/prompt")[0]["params"]["prompt"][0]["text"];
    let prompt = prompt.as_str().unwrap();
    assert!(prompt.starts_with("Name this session."), "{prompt}");
    assert!(
        prompt.contains("\"title\""),
        "the schema is written in: {prompt}"
    );
    assert_eq!(
        fake.received("session/delete")[0]["params"],
        json!({ "sessionId": "acp-session" })
    );
    assert!(
        fake.received("session/close").is_empty(),
        "a deleted session is not closed too"
    );
    fake.wait_for("its stdin closing", |line| {
        line.get("stdin_closed").is_some()
    })
    .await;
}

#[tokio::test]
async fn an_errand_declines_what_it_asks_permission_for_and_closes_a_session_it_cannot_delete() {
    let fake = Fake::new();
    let script = provider_answering(
        json!({ "sessionCapabilities": { "close": {} } }),
        Rule::on("session/prompt")
            .send(permission_request("perm"))
            .hold(),
    )
    .rule(
        Rule::on_reply("perm")
            .send(message_chunk("{\"title\": \"Declined\"}"))
            .answer_held("session/prompt", json!({ "stopReason": "end_turn" })),
    );
    // Whatever the Provider's posture for the user's own Sessions.
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();

    let answer = run(&runtime, errand(&workspace))
        .await
        .expect("the Errand answers");

    assert_eq!(answer.reply, json!({ "title": "Declined" }));
    let replies = fake
        .logged()
        .into_iter()
        .filter(|line| line["id"] == "perm" && line.get("result").is_some())
        .collect::<Vec<_>>();
    assert_eq!(
        replies[0]["result"]["outcome"],
        json!({ "outcome": "selected", "optionId": "no" })
    );
    assert_eq!(fake.received("session/close").len(), 1);
    assert!(fake.received("session/delete").is_empty());
}

#[tokio::test]
async fn an_errand_naming_no_messages_is_answered_from_the_last_after_a_tool_call() {
    let fake = Fake::new();
    let script = provider_answering(
        json!({}),
        Rule::on("session/prompt")
            .send(message_chunk("{\"title\": "))
            .send(message_chunk("\"Draft\"}"))
            .send(update(json!({
                "sessionUpdate": "tool_call", "toolCallId": "look", "title": "Look around",
                "kind": "read", "status": "completed"
            })))
            .send(message_chunk("{\"title\": \"Final\"}"))
            .result(json!({ "stopReason": "end_turn" })),
    );
    let runtime = runtime(&fake, &script);
    let workspace = Workspace::new();

    let answer = run(&runtime, errand(&workspace))
        .await
        .expect("the Errand answers");

    assert_eq!(answer.reply, json!({ "title": "Final" }));
}

#[tokio::test]
async fn an_errand_answered_with_no_json_fails_carrying_what_it_consumed() {
    let fake = Fake::new();
    let script = provider_answering(
        json!({}),
        Rule::on("session/prompt")
            .send(message_chunk("I would rather not say."))
            // Credits are no dollars, and are not read as any.
            .send(cost_update(3.0, "credits"))
            .result(json!({
                "stopReason": "end_turn",
                "usage": { "inputTokens": 50, "outputTokens": 5 }
            })),
    );
    let runtime = runtime(&fake, &script);

    let workspace = Workspace::new();

    let failed = run(&runtime, errand(&workspace))
        .await
        .expect_err("the Errand fails");

    assert!(
        failed.error.to_string().contains("no JSON object"),
        "{}",
        failed.error
    );
    assert_eq!(
        failed
            .consumption
            .usage
            .as_ref()
            .and_then(|usage| usage.output_tokens),
        Some(5)
    );
    assert_eq!(failed.consumption.cost, None);
}

#[tokio::test]
async fn an_errand_whose_provider_reports_no_cost_is_estimated_at_its_models_rates() {
    let fake = Fake::new();
    let script = provider_answering(
        json!({}),
        Rule::on("session/prompt")
            .send(message_chunk("{\"title\": \"Priced\"}"))
            .result(json!({
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 1_000_000, "cachedReadTokens": 1_000_000,
                    "outputTokens": 100_000, "totalTokens": 2_100_000
                }
            })),
    );
    let pricing = PricingSource::holding(&json!({
        "google": { "models": { "pro": {
            "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.15 }
        } } }
    }));
    let runtime = runtime(&fake, &script).with_pricing_source(std::sync::Arc::new(pricing));

    let answer = run(&runtime, errand(&Workspace::new()))
        .await
        .expect("the Errand answers");

    assert_eq!(
        answer
            .consumption
            .cost
            .map(|cost| (cost.cost(), cost.basis())),
        Some((Cost::from_usd(4.65).unwrap(), CostBasis::Estimated)),
        "$3 of fresh input, $0.15 of cache reads and $1.50 of output"
    );
}

#[tokio::test]
async fn an_errand_let_go_of_at_its_deadline_ends_its_process_at_once() {
    let fake = Fake::new();
    let script =
        provider_answering(json!({}), Rule::on("session/prompt").hold()).linger_after_eof();
    // An exit grace far beyond the test's bound: only ending the process at once beats it.
    let runtime = runtime(&fake, &script).with_process_exit_grace(DEADLINE * 3);
    let workspace = Workspace::new();

    let abandoned = async {
        let errand = runtime.run_errand(errand(&workspace));
        tokio::pin!(errand);
        tokio::select! {
            ended = &mut errand => panic!("the Errand never answers: {ended:?}"),
            _ = fake.wait_for("the prompt", |line| line["method"] == "session/prompt") => {}
        }
        // The deadline passes: the Errand is dropped where it stands.
    };
    timeout(DEADLINE, abandoned)
        .await
        .expect("the prompt is sent");

    let started = Instant::now();
    while !runtime.processes.is_idle() {
        assert!(
            started.elapsed() < DEADLINE,
            "the Errand's process outlived the Errand"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        !fake
            .logged()
            .iter()
            .any(|line| line.get("stdin_closed").is_some()),
        "the process was ended, not asked to stop"
    );
    assert!(started.elapsed() < SHORT * 50);
}
