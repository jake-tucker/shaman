//! A Client reads the Usage Metrics and the Insights of the Server it asks,
//! and one asking a Remote is answered by the Remote exactly as
//! its own Server answers it. What each read adds up is the Session store's to
//! show.
use super::*;
use shaman::{
    managed_client::OriginClient,
    protocol::{
        InsightsQuery, InsightsReport, SessionError, SessionErrorCode, SessionTimestamp,
        UsageMetricsBreakdown, UsageMetricsBucket, UsageMetricsInterval, UsageMetricsQuery,
    },
};

fn both_ways(pair: &PairedServers) -> [(&'static str, OriginClient); 2] {
    [
        ("locally", pair.serving_client.for_origin(Origin::Local)),
        (
            "through a Remote",
            pair.connecting_client
                .for_origin(Origin::Remote("workstation".to_owned())),
        ),
    ]
}

#[tokio::test]
async fn usage_metrics_are_read_from_the_server_a_client_names() {
    let pair = paired_servers("usage-metrics-origin").await;
    let day = UsageMetricsInterval {
        start: SessionTimestamp(1_000),
        end: SessionTimestamp(86_401_000),
    };

    for (way, client) in both_ways(&pair) {
        let report = client
            .usage_metrics(&UsageMetricsQuery {
                buckets: vec![day],
                breakdown: UsageMetricsBreakdown::Model,
                model_view: Default::default(),
                comparison: None,
                top_sessions: 5,
            })
            .await
            .unwrap_or_else(|error| panic!("{way}: {error:#}"));

        assert_eq!(
            report.buckets,
            vec![UsageMetricsBucket::default()],
            "{way}: one bucket, as asked, holding nothing"
        );
        assert_eq!(report.earliest_at, None, "{way}");
        assert_eq!(
            report.top_sessions,
            Vec::new(),
            "{way}: no Session cost anything"
        );
    }
    pair.shutdown().await;
}

#[tokio::test]
async fn insights_are_read_from_the_server_a_client_names() {
    let pair = paired_servers("insights-origin").await;
    let day = UsageMetricsInterval {
        start: SessionTimestamp(1_000),
        end: SessionTimestamp(86_401_000),
    };

    for (way, client) in both_ways(&pair) {
        let report = client
            .insights(&InsightsQuery { interval: day })
            .await
            .unwrap_or_else(|error| panic!("{way}: {error:#}"));
        assert_eq!(
            report,
            InsightsReport::default(),
            "{way}: no Turn worked in the span"
        );

        let error = client
            .insights(&InsightsQuery {
                interval: UsageMetricsInterval {
                    start: day.end,
                    end: day.start,
                },
            })
            .await
            .expect_err("an interval ending before it begins is refused");
        let refusal = error
            .downcast_ref::<SessionError>()
            .unwrap_or_else(|| panic!("{way}: a typed refusal: {error:#}"));
        assert_eq!(
            refusal.code,
            SessionErrorCode::InvalidUsageMetricsQuery,
            "{way}: {refusal:?}"
        );
    }
    pair.shutdown().await;
}
