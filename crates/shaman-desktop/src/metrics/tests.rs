//! Headless UI and runtime-seam tests for the desktop Usage Metrics view.

use std::cell::Cell;
use std::rc::Rc;

use rune::{Key as RuneKey, KeyEvent, Mods, Runtime};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::metrics::{MetricsMeasure, MetricsRange, MetricsReadRefusal};
use shaman_client_model::remotes::{RemoteRenamed, RemoteRenames};
use shaman_client_runtime::{RuntimeEvent, RuntimeRequest};
use shaman_protocol::{
    Outlook, SessionTimestamp, UsageMetricsAggregate, UsageMetricsBreakdown, UsageMetricsBucket,
    UsageMetricsModelView, UsageMetricsReport,
};
use uuid::Uuid;

use super::{ChartStyle, METRICS_BUTTON_KEY, MetricsLens, ToolsSort};
use crate::run::Ask;
use crate::scenes::sample_metrics_reports;
use crate::testing::{Opening, asked, find, hand, pose, press, running, text_of};
use crate::window::{SessionClock, Window};

const BARE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
    cmd: false,
    logo: false,
};

/// Fixed timestamp matching `sample_metrics_reports` (`2026-04-17 15:00:00 UTC`).
const FIXED_NOW_MS: u64 = 1_776_438_000_000;

fn send_key(rt: &mut Runtime<Window>, key: RuneKey) {
    rt.key(KeyEvent { key, mods: BARE });
    rt.frame(0.0);
}

fn send_char(rt: &mut Runtime<Window>, ch: &str) {
    rt.key(KeyEvent {
        key: RuneKey::Text(ch.to_owned()),
        mods: BARE,
    });
    rt.frame(0.0);
}

/// Opens an attached window wired to a test `Replies` stream and pinned to UTC + `FIXED_NOW_MS`.
fn attached_running() -> (
    Runtime<Window>,
    shaman_client_runtime::Replies<crate::run::Desktop>,
) {
    let mut rt = Opening::new().open().rt;
    rt.update(|w, _| {
        w.session_clock = SessionClock::at(Rc::new(Cell::new(FIXED_NOW_MS)));
        w.metrics.zone_override = Some(jiff::tz::TimeZone::UTC);
    });
    let mut replies = running(&mut rt);
    // Drain initial attach asks (settings/listing/landing resolution).
    let _ = asked(&mut replies);
    (rt, replies)
}

/// Extracts `(usage_id, insights_id, workspaces_id)` from asks emitted when opening or refreshing Metrics.
fn extract_metrics_asks(asks: &[Ask]) -> (Option<Uuid>, Option<(Uuid, Uuid)>) {
    let mut usage_id = None;
    let mut insights_pair = None;
    for ask in asks {
        match ask {
            Ask::Runtime(RuntimeRequest::ReadUsageMetrics { request_id, .. }) => {
                usage_id = Some(*request_id);
            }
            Ask::Runtime(RuntimeRequest::ReadInsightsAndWorkspaces {
                request_id,
                workspaces_request_id,
                ..
            }) => {
                insights_pair = Some((*request_id, *workspaces_request_id));
            }
            _ => {}
        }
    }
    (usage_id, insights_pair)
}

#[test]
fn sidebar_button_opens_and_closes_metrics_and_restores_aside_state() {
    let (mut rt, mut replies) = attached_running();
    // Shut the Aside beforehand so we verify opening reveals the Inspector and closing shuts it again.
    rt.update(|w, _| {
        w.panes.aside.set_open(false);
        w.panes.settle();
    });
    rt.frame(0.0);
    assert!(!rt.state.panes.aside.is_open());

    press(&mut rt, METRICS_BUTTON_KEY);
    assert!(rt.state.metrics.is_open());
    assert!(rt.state.panes.aside.is_open());
    assert!(find(&rt, "metrics-main").is_some());
    assert!(find(&rt, "metrics-inspector").is_some());
    assert!(find(&rt, "metrics-loading").is_some());
    assert_eq!(text_of(&rt, "band-title"), "Metrics");
    assert_eq!(text_of(&rt, "band-outlook"), "· Local");

    let asks = asked(&mut replies);
    let (usage_id, insights_pair) = extract_metrics_asks(&asks);
    assert!(usage_id.is_some(), "opening must ask ReadUsageMetrics");
    assert!(
        insights_pair.is_some(),
        "opening must ask ReadInsightsAndWorkspaces"
    );

    // Pressing Done closes Metrics and restores the Aside to its prior shut state.
    press(&mut rt, "metrics-done");
    assert!(!rt.state.metrics.is_open());
    assert!(!rt.state.panes.aside.is_open());
    assert!(find(&rt, "metrics-main").is_none());
}

#[test]
fn metrics_opens_its_inspector_whatever_the_room_and_puts_the_aside_back_as_it_was() {
    let (mut rt, _replies) = attached_running();
    let width = |rt: &mut Runtime<Window>, width: f32| {
        rt.set_viewport((width, 800.0), 2.0);
        for _ in 0..6 {
            rt.frame(0.5);
        }
    };
    width(&mut rt, 960.0);
    assert!(
        !rt.state.panes.aside.is_open(),
        "there is no room for all three"
    );
    press(&mut rt, METRICS_BUTTON_KEY);
    width(&mut rt, 960.0);
    assert!(rt.state.panes.aside.is_open() && rt.state.panes.sidebar.is_open());
    press(&mut rt, METRICS_BUTTON_KEY);
    width(&mut rt, 960.0);
    assert!(!rt.state.panes.aside.is_open());
}

#[test]
fn semantic_command_opens_and_lands_usage_insights_and_workspaces() {
    let (mut rt, mut replies) = attached_running();
    let mut handled = false;
    rt.update(|w, tx| handled = w.run_command(SemanticCommandId::MetricsShow, tx));
    rt.frame(0.0);
    assert!(handled);
    assert!(rt.state.metrics.is_open());

    let asks = asked(&mut replies);
    let (usage_id, insights_pair) = extract_metrics_asks(&asks);
    let usage_id = usage_id.expect("usage read ask");
    let (insights_id, workspaces_id) = insights_pair.expect("insights + workspaces read ask");

    let (_, usage, insights, _) = sample_metrics_reports(&jiff::tz::TimeZone::UTC);
    hand(
        &mut rt,
        RuntimeEvent::UsageMetricsRead {
            request_id: usage_id,
            result: Ok(Box::new(usage.clone())),
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::InsightsRead {
            request_id: insights_id,
            result: Ok(Box::new(insights)),
        },
    );
    hand(
        &mut rt,
        RuntimeEvent::UsageMetricsRead {
            request_id: workspaces_id,
            result: Ok(Box::new(usage)),
        },
    );

    assert!(find(&rt, "metrics-loading").is_none());
    assert!(find(&rt, "metrics-chart-area").is_some());
    assert!(find(&rt, "metrics-top-sessions").is_some());
    assert!(find(&rt, "metrics-inspector-summary").is_some());
    assert!(find(&rt, "metrics-cache-savings").is_some());
    assert!(find(&rt, "metrics-share-section").is_some());
    assert!(find(&rt, "metrics-donut").is_some());
    assert!(find(&rt, "metrics-token-mix").is_some());
}

#[test]
fn all_time_range_probes_earliest_work_then_requests_buckets() {
    let (mut rt, mut replies) = attached_running();
    press(&mut rt, METRICS_BUTTON_KEY);
    let _ = asked(&mut replies);

    rt.update(|w, _| w.choose_metrics_range(MetricsRange::AllTime));
    rt.frame(0.0);

    let asks = asked(&mut replies);
    let probe_id = asks
        .iter()
        .find_map(|ask| match ask {
            Ask::Runtime(RuntimeRequest::ReadUsageMetrics {
                request_id, query, ..
            }) if query.buckets.is_empty() => Some(*request_id),
            _ => None,
        })
        .expect("AllTime with unknown earliest_at must send zero-bucket earliest-work probe");

    let earliest = SessionTimestamp(FIXED_NOW_MS - 60 * 86_400_000);
    let probe_report = UsageMetricsReport {
        buckets: Vec::new(),
        across_buckets: UsageMetricsBucket::default(),
        untimed: UsageMetricsBucket::default(),
        across_buckets_and_untimed: UsageMetricsAggregate::default(),
        comparison: None,
        earliest_at: Some(earliest),
        keys: Vec::new(),
        top_sessions: Vec::new(),
    };
    hand(
        &mut rt,
        RuntimeEvent::UsageMetricsRead {
            request_id: probe_id,
            result: Ok(Box::new(probe_report)),
        },
    );

    let follow_up = asked(&mut replies);
    let has_bucketed_query = follow_up.iter().any(|ask| {
        matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ReadUsageMetrics { query, .. })
                if !query.buckets.is_empty()
        )
    });
    assert!(
        has_bucketed_query,
        "after earliest_at probe lands, window must issue bucketed AllTime ReadUsageMetrics"
    );
}

#[test]
fn spending_controls_measure_breakdown_model_view_style_and_series_toggle() {
    let (mut rt, mut replies) = attached_running();
    pose(&mut rt, "metrics");
    let _ = asked(&mut replies);

    // Measure switch does not re-query the Server.
    rt.update(|w, _| w.choose_metrics_measure(MetricsMeasure::Tokens));
    rt.frame(0.0);
    assert_eq!(rt.state.metrics.measure, MetricsMeasure::Tokens);
    assert!(asked(&mut replies).is_empty());

    // Chart style switch toggles between Area and Bars.
    rt.update(|w, _| w.metrics.chart_style = ChartStyle::Bars);
    rt.frame(0.0);
    assert!(find(&rt, "metrics-chart-bars").is_some());
    assert!(find(&rt, "metrics-chart-area").is_none());

    // Breakdown switch asks a fresh ReadUsageMetrics with Provider breakdown.
    rt.update(|w, _| w.choose_metrics_breakdown(UsageMetricsBreakdown::Provider));
    rt.frame(0.0);
    let asks = asked(&mut replies);
    assert!(asks.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ReadUsageMetrics { query, .. })
            if query.breakdown == UsageMetricsBreakdown::Provider
    )));

    // Switching back to Model allows toggling Selected vs Actual model view.
    rt.update(|w, _| w.choose_metrics_breakdown(UsageMetricsBreakdown::Model));
    let _ = asked(&mut replies);
    rt.update(|w, _| w.choose_metrics_model_view(UsageMetricsModelView::Actual));
    rt.frame(0.0);
    let asks = asked(&mut replies);
    assert!(asks.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ReadUsageMetrics { query, .. })
            if query.model_view == UsageMetricsModelView::Actual
    )));
}

#[test]
fn bucket_selection_pivots_inspector_and_escape_clears_selection_before_closing() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "metrics");

    assert!(find(&rt, "metrics-inspector-summary").is_some());
    assert!(find(&rt, "metrics-inspector-bucket").is_none());

    // Select a day bucket -> Inspector switches to bucket drill-down.
    press(&mut rt, "metrics-bucket-10");
    assert_eq!(rt.state.metrics.selected_bucket, Some(10));
    assert!(find(&rt, "metrics-inspector-bucket").is_some());
    assert!(find(&rt, "metrics-inspector-summary").is_none());

    // First Esc clears the bucket selection and keeps Metrics open.
    send_key(&mut rt, RuneKey::Escape);
    assert_eq!(rt.state.metrics.selected_bucket, None);
    assert!(rt.state.metrics.is_open());
    assert!(find(&rt, "metrics-inspector-summary").is_some());

    // Second Esc closes Metrics.
    send_key(&mut rt, RuneKey::Escape);
    assert!(!rt.state.metrics.is_open());
}

#[test]
fn inspector_share_donut_toggles_between_breakdown_and_role() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "metrics");

    assert!(!rt.state.metrics.ring_delegation);
    let before = text_of(&rt, "metrics-share-section");
    assert!(before.contains("Claude Opus 4.6"));

    rt.update(|w, _| w.metrics.ring_delegation = true);
    rt.frame(0.0);
    let after = text_of(&rt, "metrics-share-section");
    assert!(
        after.contains("Own sessions") && after.contains("Subagents"),
        "Role donut must list delegation roles: {after}"
    );
}

#[test]
fn series_pill_press_toggles_visibility_and_new_session_closes_metrics() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "metrics");

    assert!(rt.state.metrics.hidden_series.is_empty());
    press(&mut rt, "metrics-series-0");
    assert_eq!(rt.state.metrics.hidden_series.len(), 1);
    press(&mut rt, "metrics-series-0");
    assert!(rt.state.metrics.hidden_series.is_empty());

    // Invoking SessionNew closes Metrics cleanly and returns to Landing.
    rt.update(|w, tx| {
        assert!(w.run_command(SemanticCommandId::SessionNew, tx));
    });
    rt.frame(0.0);
    assert!(!rt.state.metrics.is_open());
}

#[test]
fn cadence_and_reliability_lenses_render_and_support_interactions() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "metrics-cadence");

    assert!(find(&rt, "metrics-heatmap").is_some());
    assert!(find(&rt, "metrics-turns").is_some());
    assert!(find(&rt, "metrics-workspaces").is_some());

    // Clicking a populated heatmap cell updates selection and inspector.
    press(&mut rt, "metrics-heat-0-10");
    assert_eq!(rt.state.metrics.selected_heatmap, Some((0, 10)));
    assert!(find(&rt, "metrics-inspector-reset").is_some());

    // Reset button clears the heatmap selection back to the period summary.
    press(&mut rt, "metrics-inspector-reset");
    assert_eq!(rt.state.metrics.selected_heatmap, None);

    // Clicking a duration bin selects it.
    press(&mut rt, "metrics-duration-bin-1");
    assert_eq!(rt.state.metrics.selected_duration_bin, Some(1));

    // Switch to Reliability lens and verify tools, approvals, compactions, and sort toggle.
    rt.update(|w, _| w.choose_metrics_lens(MetricsLens::Reliability));
    rt.frame(0.0);
    assert!(find(&rt, "metrics-tools").is_some());
    assert!(find(&rt, "metrics-approvals").is_some());
    assert!(find(&rt, "metrics-compactions").is_some());
    assert_eq!(rt.state.metrics.tools_sort, ToolsSort::Uses);

    press(&mut rt, "metrics-tools-sort");
    assert_eq!(rt.state.metrics.tools_sort, ToolsSort::Failures);
}

#[test]
fn clicking_workspace_row_drills_into_spending_workspace_breakdown() {
    let (mut rt, mut replies) = attached_running();
    pose(&mut rt, "metrics-cadence");
    let _ = asked(&mut replies);

    press(&mut rt, "metrics-workspace-0");
    assert_eq!(rt.state.metrics.lens, MetricsLens::Spending);
    assert_eq!(rt.state.metrics.breakdown, UsageMetricsBreakdown::Workspace);
    let asks = asked(&mut replies);
    assert!(asks.iter().any(|ask| matches!(
        ask,
        Ask::Runtime(RuntimeRequest::ReadUsageMetrics { query, .. })
            if query.breakdown == UsageMetricsBreakdown::Workspace
    )));
}

#[test]
fn clicking_top_session_closes_metrics_and_opens_session() {
    let (mut rt, mut replies) = attached_running();
    pose(&mut rt, "metrics");
    let _ = asked(&mut replies);

    press(&mut rt, "metrics-session-0");
    assert!(
        !rt.state.metrics.is_open(),
        "opening a top session must close Metrics"
    );
    let asks = asked(&mut replies);
    assert!(
        asks.iter().any(|ask| matches!(
            ask,
            Ask::Runtime(RuntimeRequest::ViewAndAttach(_))
                | Ask::Runtime(RuntimeRequest::Attach(_))
        )),
        "opening a top session must ask runtime to open that session"
    );
}

#[test]
fn error_empty_and_stale_refresh_states_render_and_retry() {
    let (mut rt, mut replies) = attached_running();
    pose(&mut rt, "metrics-empty");
    assert!(find(&rt, "metrics-empty").is_some());

    pose(&mut rt, "metrics-error");
    assert!(find(&rt, "metrics-error").is_some());
    assert!(find(&rt, "metrics-retry").is_some());

    // Pressing Try again emits fresh usage + insights reads.
    let _ = asked(&mut replies);
    press(&mut rt, "metrics-retry");
    let (usage_id, insights_pair) = extract_metrics_asks(&asked(&mut replies));
    assert!(usage_id.is_some());
    assert!(insights_pair.is_some());

    // Pressing `r` while a report is shown keeps the report visible and shows stale error if refresh fails.
    pose(&mut rt, "metrics");
    let _ = asked(&mut replies);
    send_char(&mut rt, "r");
    let (refresh_id, _) = extract_metrics_asks(&asked(&mut replies));
    let refresh_id = refresh_id.expect("`r` key must trigger refresh read");
    assert!(find(&rt, "metrics-refreshing").is_some());

    hand(
        &mut rt,
        RuntimeEvent::UsageMetricsRead {
            request_id: refresh_id,
            result: Err(MetricsReadRefusal::Failed("temporary blip".to_owned())),
        },
    );
    assert!(find(&rt, "metrics-stale-error").is_some());
    assert!(
        find(&rt, "metrics-chart-area").is_some(),
        "stale figures stay visible under a refresh error banner"
    );
}

#[test]
fn outlook_turn_drops_foreign_reports_and_rename_rekeys_origin() {
    let mut rt = Opening::new().open().rt;
    pose(&mut rt, "metrics");

    // Rename test: seed a remote report and rename studio -> buildbox.
    let zone = jiff::tz::TimeZone::UTC;
    let (buckets, usage, insights, workspaces) = sample_metrics_reports(&zone);
    let studio = Outlook::Remote("studio".to_owned());
    let buildbox = Outlook::Remote("buildbox".to_owned());
    rt.update(move |w, _| {
        w.metrics.pose_reports(
            super::PosedMetricsReports {
                origin: studio,
                range: MetricsRange::ThirtyDays,
                buckets,
                usage,
                insights,
                workspaces,
            },
            &zone,
        );
        let renames = RemoteRenames::from_renamed(&[RemoteRenamed {
            from: "studio".to_owned(),
            to: "buildbox".to_owned(),
        }]);
        w.metrics.rename_origins(&renames);
    });
    assert!(matches!(
        rt.state.metrics.usage_content(&buildbox),
        super::UsageContent::Report { .. }
    ));

    // Turning toward Local drops the buildbox reports and any refusal from buildbox.
    rt.update(|w, _| {
        w.metrics.pose_refusal(
            buildbox,
            MetricsRange::ThirtyDays,
            MetricsReadRefusal::Failed("remote down".to_owned()),
        );
        w.metrics.turn_toward(&Outlook::Local);
    });
    assert!(matches!(
        rt.state.metrics.usage_content(&Outlook::Local),
        super::UsageContent::Reading
    ));
}

#[test]
fn palette_metrics_from_sidebar_does_not_trap_focus_and_controls_expose_a11y() {
    let (mut rt, mut replies) = attached_running();
    // Focus Sidebar search, then invoke Show metrics via Command Palette.
    rt.update(|w, tx| {
        w.switch_session(tx);
        assert!(w.open_palette());
        w.model.command_palette_mut().set_query("metrics");
    });
    rt.frame(0.0);
    send_key(&mut rt, RuneKey::Enter);

    assert!(rt.state.metrics.is_open());
    assert!(
        !rt.state.sidebar.search.focused,
        "activating Show metrics from palette must not restore focus into sidebar search"
    );

    // Controls expose accessible roles and labels.
    for (key, expected_role) in [
        (METRICS_BUTTON_KEY, "button"),
        ("metrics-refresh", "button"),
        ("metrics-done", "button"),
    ] {
        let info = crate::testing::element(&rt, key);
        assert_eq!(info.role, expected_role, "{key} role");
        assert!(
            info.label.as_deref().is_some_and(|l| !l.is_empty()),
            "{key} must expose a non-empty label"
        );
    }

    // Esc closes Metrics cleanly because focus is not trapped in sidebar.search.
    send_key(&mut rt, RuneKey::Escape);
    assert!(!rt.state.metrics.is_open());

    // Refreshing on Cadence keeps cached Insights visible and surfaces stale refresh error on failure.
    pose(&mut rt, "metrics-cadence");
    let _ = asked(&mut replies);
    send_char(&mut rt, "r");
    let (_, insights_pair) = extract_metrics_asks(&asked(&mut replies));
    let (insights_id, _) = insights_pair.expect("refresh on Cadence must ask Insights");
    assert!(
        find(&rt, "metrics-heatmap").is_some(),
        "refreshing must keep existing Cadence heatmap visible"
    );
    assert!(find(&rt, "metrics-refreshing").is_some());

    hand(
        &mut rt,
        RuntimeEvent::InsightsRead {
            request_id: insights_id,
            result: Err(MetricsReadRefusal::Failed("insights blip".to_owned())),
        },
    );
    assert!(find(&rt, "metrics-stale-error").is_some());
    assert!(find(&rt, "metrics-heatmap").is_some());

    // Clicking a heatmap cell clears any selected bucket and exposes Reset + Clear button a11y.
    rt.update(|w, _| w.metrics.selected_bucket = Some(4));
    rt.frame(0.0);
    press(&mut rt, "metrics-heat-0-10");
    assert_eq!(rt.state.metrics.selected_bucket, None);
    assert_eq!(rt.state.metrics.selected_heatmap, Some((0, 10)));
    for key in ["metrics-inspector-reset", "metrics-heatmap-clear"] {
        let info = crate::testing::element(&rt, key);
        assert_eq!(info.role, "button", "{key} role");
        assert!(
            info.label.as_deref().is_some_and(|l| !l.is_empty()),
            "{key} label"
        );
    }
}
