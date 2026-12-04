//! A remote brokered Subagent is metered on its Serving Server alone
//! (ADR-0040, ADR-0095): what it consumes there never rolls into the parent
//! Session's Usage, its tree Cost, nor the Usage Metrics or Insights of the
//! Server whose Session spawned it.

use shaman::protocol::{
    Cost, InsightsQuery, InsightsReport, SessionTimestamp, Usage, UsageMetricsBreakdown,
    UsageMetricsInterval, UsageMetricsModelView, UsageMetricsQuery, UsageMetricsReport,
};
use shaman::provider::MeteredCost;

use super::*;

fn all_of_time() -> UsageMetricsInterval {
    UsageMetricsInterval {
        start: SessionTimestamp(0),
        end: SessionTimestamp(i64::MAX as u64),
    }
}

async fn usage_metrics(server: &HostedServer) -> UsageMetricsReport {
    server
        .ask(
            Method::POST,
            "/v1/usage-metrics",
            Some(
                &serde_json::to_value(UsageMetricsQuery {
                    buckets: vec![all_of_time()],
                    breakdown: UsageMetricsBreakdown::Model,
                    model_view: UsageMetricsModelView::Selected,
                    comparison: None,
                    top_sessions: 5,
                })
                .expect("a query serializes"),
            ),
        )
        .await
        .json()
        .await
        .expect("decode the Usage Metrics")
}

async fn insights(server: &HostedServer) -> InsightsReport {
    server
        .ask(
            Method::POST,
            "/v1/usage-metrics/insights",
            Some(
                &serde_json::to_value(InsightsQuery {
                    interval: all_of_time(),
                })
                .expect("a query serializes"),
            ),
        )
        .await
        .json()
        .await
        .expect("decode the Insights")
}

#[tokio::test]
async fn what_a_remote_subagent_consumes_reaches_nothing_the_spawning_server_counts() {
    let mut paired = PairedServers::start("remote-delegation-metering", timings()).await;
    let mut delegating = delegating(&mut paired.peer).await;
    let (session_id, provider) = working_remote(&mut paired, &mut delegating).await;
    let before = usage_metrics(&paired.peer).await;

    provider
        .emit_and_wait_until_observed(ProviderEvent::Usage {
            usage: Usage {
                fresh_input_tokens: Some(4_000),
                output_tokens: Some(1_000),
                ..Usage::default()
            },
            cost: Some(MeteredCost::reported(Cost::from_usd(0.25).unwrap())),
            model_shares: Vec::new(),
        })
        .await;
    complete(&provider).await;
    steered_reports(&mut delegating.caller_provider).await;
    let parent = read_until(
        &paired.peer,
        delegating.caller,
        "the remote stretch settles here",
        |snapshot| {
            latest_row_status(snapshot, session_id).map(|(status, _)| status)
                == Some(ActivityStatus::Completed)
        },
    )
    .await;

    assert_eq!(
        parent.subagent_usage, None,
        "no Usage rolls up from the Remote"
    );
    assert_eq!(
        parent.total_cost, parent.own_cost,
        "the parent's tree Cost is its own"
    );
    let after = usage_metrics(&paired.peer).await;
    assert_eq!(
        after.across_buckets_and_untimed, before.across_buckets_and_untimed,
        "the spawning Server's Usage Metrics are unmoved"
    );
    assert_eq!(
        insights(&paired.peer)
            .await
            .delegation
            .brokered_subagents
            .amount,
        None,
        "nor are its Insights"
    );
    assert_eq!(
        insights(&paired.serving)
            .await
            .delegation
            .brokered_subagents
            .amount,
        Cost::from_usd(0.25),
        "the Remote meters it"
    );
    paired.shutdown().await;
}
