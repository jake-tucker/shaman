//! A remote brokered Subagent is metered on the Serving Server alone
//! (ADR-0040, ADR-0095): counted in its Usage Metrics and Insights, among the
//! brokered Subagents, but no top Session of its own, and no listing's — so
//! no Client of that Server is ever called to it.

use shaman::protocol::{
    Cost, CountedCost, InsightsQuery, InsightsReport, SessionTimestamp, Usage,
    UsageMetricsBreakdown, UsageMetricsInterval, UsageMetricsModelView, UsageMetricsQuery,
    UsageMetricsReport,
};
use shaman::provider::MeteredCost;

use super::*;

/// All of time.
fn all_of_time() -> UsageMetricsInterval {
    UsageMetricsInterval {
        start: SessionTimestamp(0),
        end: SessionTimestamp(i64::MAX as u64),
    }
}

#[tokio::test]
async fn the_serving_server_meters_a_peers_subagent_as_a_subagent_and_no_top_session() {
    let mut paired = PairedServers::start("remote-metering", timings()).await;
    let (session_id, provider) = working_subagent(&mut paired).await;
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
    read_until(
        &paired.serving,
        session_id,
        "its stretch settles",
        |snapshot| snapshot.turns[0].settled_at.is_some(),
    )
    .await;

    let report: UsageMetricsReport = paired
        .serving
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
                .unwrap(),
            ),
        )
        .await
        .json()
        .await
        .expect("decode the Usage Metrics");
    assert_eq!(
        report.across_buckets_and_untimed.cost,
        CountedCost {
            amount: Cost::from_usd(0.25),
            is_partial: false,
        },
        "its Cost is counted where it worked"
    );
    assert_eq!(
        report.across_buckets_and_untimed.fresh_input_tokens,
        Some(4_000)
    );
    assert!(
        report.top_sessions.is_empty(),
        "but it is no top Session here: {:?}",
        report.top_sessions
    );

    let insights: InsightsReport = paired
        .serving
        .ask(
            Method::POST,
            "/v1/usage-metrics/insights",
            Some(
                &serde_json::to_value(InsightsQuery {
                    interval: all_of_time(),
                })
                .unwrap(),
            ),
        )
        .await
        .json()
        .await
        .expect("decode the Insights");
    assert_eq!(
        insights.delegation.brokered_subagents,
        CountedCost {
            amount: Cost::from_usd(0.25),
            is_partial: false,
        },
        "it is counted among the brokered Subagents"
    );
    assert_eq!(insights.delegation.own_sessions.amount, None);

    paired.shutdown().await;
}
