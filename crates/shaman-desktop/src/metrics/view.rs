//! Production "Workbench split" UI for the desktop Usage Metrics view.
//!
//! - [`view_main`] draws the main pane: top lens & range toolbar (`Spending`, `Cadence`,
//!   `Reliability`), inline status/refresh/untimed notices, and the active lens content.
//! - [`view_inspector`] draws the right Aside pane: live drill-down for a selected chart bucket or
//!   heatmap hour, or the default Period Summary KPIs + Cache savings + interactive Share donut
//!   (`Breakdown | Role`) + Token mix.

use rune::{Color, Cursor, El, ScrollSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Menu, SegmentedControl,
    Spinner,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::metrics::{
    MetricsMachine, MetricsMeasure, MetricsRange, MetricsReadRefusal,
};
use shaman_client_model::remotes::machine_label;
use shaman_protocol::{
    Cost, DelegationInsights, InsightsReport, Origin, UsageMetricsAggregate, UsageMetricsBreakdown,
    UsageMetricsModelView, UsageMetricsReport,
};

use crate::sessions::head::machine_item;
use crate::theme::Styles;
use crate::window::Window;

use super::calendar::{
    RangeBuckets, range_compared_with, range_index, range_label, range_no_usage, range_short_label,
    range_within,
};
use super::charts::{
    delta_badge, donut_chart, format_series_figure, share_bar, stacked_bar_chart, token_mix_strip,
    trend_area_chart, turn_duration_histogram, weekday_heatmap,
};
use super::report::{
    DAY_NAMES, Figure, Series, SeriesTone, WorkspaceRow, build_series, compact_cost, compact_count,
    figure_of, format_duration_ms, format_estimated_saving, format_figure, format_freed_share,
    grouped_count, holds_anything, holds_usage, percent_change, points_change, report_is_empty,
    share_label, stated_cost, tool_label, value_of,
};
use super::{
    ChartStyle, InsightsContent, KeptInsights, MetricsLens, ToolsSort, UsageContent,
    WorkspacesContent,
};

/// The control opening the machines the view can read.
pub(crate) const MACHINE_KEY: &str = "metrics-machine";

/// The widest that control stands, a longer name cut short.
const MACHINE_WIDTH: f32 = 180.0;

/// Ordered breakdown choices offered on the Spending lens.
const BREAKDOWNS: [UsageMetricsBreakdown; 3] = [
    UsageMetricsBreakdown::Model,
    UsageMetricsBreakdown::Provider,
    UsageMetricsBreakdown::Workspace,
];

/// Ordered model attribution choices offered under the Model breakdown.
const MODEL_VIEWS: [UsageMetricsModelView; 2] = [
    UsageMetricsModelView::Selected,
    UsageMetricsModelView::Actual,
];

fn breakdown_label(b: UsageMetricsBreakdown) -> &'static str {
    match b {
        UsageMetricsBreakdown::Model => "Model",
        UsageMetricsBreakdown::Provider => "Provider",
        UsageMetricsBreakdown::Workspace => "Workspace",
    }
}

fn breakdown_index(b: UsageMetricsBreakdown) -> usize {
    BREAKDOWNS.iter().position(|x| *x == b).unwrap_or(0)
}

fn measure_label(m: MetricsMeasure) -> &'static str {
    match m {
        MetricsMeasure::Cost => "Cost",
        MetricsMeasure::Tokens => "Tokens",
        MetricsMeasure::Sessions => "Sessions",
    }
}

fn measure_index(m: MetricsMeasure) -> usize {
    MetricsMeasure::ALL
        .iter()
        .position(|x| *x == m)
        .unwrap_or(0)
}

fn model_view_label(v: UsageMetricsModelView) -> &'static str {
    match v {
        UsageMetricsModelView::Selected => "Selected",
        UsageMetricsModelView::Actual => "Actual",
    }
}

fn model_view_index(v: UsageMetricsModelView) -> usize {
    MODEL_VIEWS.iter().position(|x| *x == v).unwrap_or(0)
}

fn display_font(base: TextStyle, size: f32, line_height: f32) -> TextStyle {
    TextStyle {
        size,
        line_height,
        features: "'tnum' 1",
        ..base
    }
}

/// Refresh icon drawn beside `Done` in the metrics toolbar (1.25pt stroke).
static REFRESH_ICON: rune::Icon = rune::Icon {
    name: "shaman-metrics-refresh",
    view: 16.0,
    body: r#"<path d="M13 8a5 5 0 1 1-1.35-3.42M13 3.25v2.6h-2.6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

/// The machines the view can read, opening a menu of them; nothing where there is none to choose between.
fn machines(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let c = &kit.c;
    let state = &window.metrics;
    let offered = MetricsMachine::offered(window.model.remotes());
    if offered.is_empty() {
        return None;
    }
    let label = machine_label(state.machine());
    let trigger = kit
        .interactive(
            row()
                .key(MACHINE_KEY)
                .h(26.0)
                .max_w(MACHINE_WIDTH)
                .px(8.0)
                .gap(4.0)
                .min_w(0.0)
                .center_y()
                .radius(kit.radius.md)
                .border(1.0, c.border_base)
                .child(
                    text(label.to_owned())
                        .key("metrics-machine-label")
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .truncate()
                        .min_w(0.0),
                )
                .child(rune::icon(kit.glyph.chevron_down, 12.0).color(c.icon_muted)),
        )
        .role("button")
        .label(format!("Metrics of {label}"))
        .focusable(true)
        .press_on_return()
        .expanded(state.choosing_machine)
        .on_press(|window: &mut Window| {
            window.metrics.choosing_machine = !window.metrics.choosing_machine;
        });
    let mut menu = Menu::new("metrics-machine-menu")
        .label("Show metrics of")
        .trigger(trigger)
        .open(state.choosing_machine)
        .min_width(180.0)
        .on_close_tx(|window: &mut Window, _| window.metrics.choosing_machine = false);
    for (place, machine) in offered.iter().enumerate() {
        menu = menu.item(
            machine_item(window, machine, kit)
                .key(machine_key(machine))
                .checked(machine == state.machine())
                .on_select_tx(move |window: &mut Window, tx: &mut Tx| {
                    window.run_command(
                        SemanticCommandId::MetricsMachineSelect { machine: place },
                        tx,
                    );
                }),
        );
    }
    Some(menu.build(kit, layer))
}

/// The key of the menu item choosing `machine`.
pub(crate) fn machine_key(machine: &Origin) -> String {
    match machine.remote_name() {
        Some(remote) => format!("metrics-machine-remote-{remote}"),
        None => "metrics-machine-local".to_owned(),
    }
}

/// Renders the Metrics main pane (`Spending` / `Cadence` / `Reliability`).
pub(crate) fn view_main(window: &Window, styles: &Styles, layer: &mut Vec<El>) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;
    let machine = state.machine();

    let lens_labels: Vec<&str> = MetricsLens::ALL.iter().map(|l| l.label()).collect();
    let lens_tabs = SegmentedControl::new(&lens_labels, Some(state.lens.index()))
        .as_tabs()
        .label("Metrics lens")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&lens) = MetricsLens::ALL.get(idx) {
                w.choose_metrics_lens(lens);
            }
        })
        .build(kit)
        .key("metrics-lens");

    let range_labels: Vec<&str> = MetricsRange::ALL
        .iter()
        .map(|&r| range_short_label(r))
        .collect();
    let range_seg = SegmentedControl::new(&range_labels, Some(range_index(state.range)))
        .label("Time range")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&r) = MetricsRange::ALL.get(idx) {
                w.choose_metrics_range(r);
            }
        })
        .build(kit)
        .key("metrics-range");

    let toolbar = row()
        .key("metrics-toolbar")
        .w_full()
        .px(20.0)
        .py(11.0)
        .justify_between()
        .center_y()
        .gap(8.0)
        .wrap()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(lens_tabs)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .children(machines(window, kit, layer))
                .child(range_seg)
                .child(
                    IconButton::new(&REFRESH_ICON)
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label("Refresh metrics")
                        .on_press(Window::refresh_metrics)
                        .build(kit)
                        .key("metrics-refresh")
                        .help("Refresh metrics (r)"),
                )
                .child(
                    Button::new("Done")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(Window::close_metrics)
                        .build(kit)
                        .key("metrics-done")
                        .help("Close metrics (Esc)"),
                ),
        );

    let mut content = col().w_full().px(20.0).pt(16.0).pb(28.0).gap(16.0);
    if let Some(why) = window.model.why_metrics_not_allowed(machine) {
        content = content.child(not_allowed_card(&why, kit));
    } else {
        // Status notice strip (stale error on refresh, refreshing spinner, or All time untimed note).
        content = content
            .children(status_banner(window, kit))
            .child(match state.lens {
                MetricsLens::Spending => spending_lens(window, machine, styles),
                MetricsLens::Cadence => cadence_lens(window, machine, styles),
                MetricsLens::Reliability => reliability_lens(window, machine, styles),
            });
    }

    col()
        .key("metrics-main")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .child(toolbar)
        .child(
            col()
                .key("metrics-main-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(content),
        )
}

fn status_banner(window: &Window, kit: &Kit) -> Option<El> {
    let c = &kit.c;
    let state = &window.metrics;
    let machine = state.machine();

    let stale_err = match state.lens {
        MetricsLens::Spending => state.stale_usage_refusal(machine),
        MetricsLens::Cadence | MetricsLens::Reliability => state.stale_insights_refusal(machine),
    };
    if let Some(refusal) = stale_err {
        return Some(
            row()
                .key("metrics-stale-error")
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .justify_between()
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("Could not refresh: {}", refusal.reason()))
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Button::new("Try again")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Mini)
                        .on_press(Window::refresh_metrics)
                        .build(kit),
                ),
        );
    }

    let refreshing = match state.lens {
        MetricsLens::Spending => {
            state.is_reading_usage(machine)
                && matches!(state.usage_content(machine), UsageContent::Report { .. })
        }
        MetricsLens::Cadence | MetricsLens::Reliability => {
            state.is_reading_insights(machine)
                && matches!(state.insights_content(machine), InsightsContent::Report(_))
        }
    };
    if refreshing {
        return Some(
            row()
                .key("metrics-refreshing")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(Spinner::new().size(12.0).build(kit))
                .child(text("Refreshing…").font(kit.ty.small).color(c.text_muted)),
        );
    }

    if state.has_untimed_turns(machine) {
        let note = match state.lens {
            MetricsLens::Spending => {
                "Turns recorded before Shaman timed turns are included in totals only."
            }
            MetricsLens::Cadence | MetricsLens::Reliability => {
                "Turns recorded before Shaman timed turns are not included in insights."
            }
        };
        return Some(
            row()
                .key("metrics-untimed-note")
                .w_full()
                .px(12.0)
                .py(7.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .child(text(note).font(kit.ty.small).color(c.text_muted).wrap()),
        );
    }

    None
}

fn spending_lens(window: &Window, machine: &Origin, styles: &Styles) -> El {
    let kit = &styles.kit;
    let state = &window.metrics;

    let measure_labels: Vec<&str> = MetricsMeasure::ALL
        .iter()
        .map(|&m| measure_label(m))
        .collect();
    let measure_seg = SegmentedControl::new(&measure_labels, Some(measure_index(state.measure)))
        .label("Measure")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&m) = MetricsMeasure::ALL.get(idx) {
                w.choose_metrics_measure(m);
            }
        })
        .build(kit)
        .key("metrics-measure");

    let bd_labels: Vec<&str> = BREAKDOWNS.iter().map(|&b| breakdown_label(b)).collect();
    let bd_seg = SegmentedControl::new(&bd_labels, Some(breakdown_index(state.breakdown)))
        .label("Breakdown")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&b) = BREAKDOWNS.get(idx) {
                w.choose_metrics_breakdown(b);
            }
        })
        .build(kit)
        .key("metrics-breakdown");

    let controls = row()
        .w_full()
        .justify_between()
        .center_y()
        .flex_wrap()
        .gap(8.0)
        .child(measure_seg)
        .child(row().gap(8.0).center_y().child(bd_seg).children(
            (state.breakdown == UsageMetricsBreakdown::Model).then(|| {
                let mv_labels: Vec<&str> =
                    MODEL_VIEWS.iter().map(|&v| model_view_label(v)).collect();
                SegmentedControl::new(&mv_labels, Some(model_view_index(state.model_view)))
                    .label("Model view")
                    .fit()
                    .on_pick(|w: &mut Window, idx, _| {
                        if let Some(&v) = MODEL_VIEWS.get(idx) {
                            w.choose_metrics_model_view(v);
                        }
                    })
                    .build(kit)
                    .key("metrics-model-view")
            }),
        ));

    let body = match state.usage_content(machine) {
        UsageContent::Reading => loading_card("Reading usage metrics…", kit),
        UsageContent::Refused(refusal) => refused_card(
            match refusal {
                MetricsReadRefusal::Refused(_) => "The server refused the usage metrics read",
                MetricsReadRefusal::Failed(_) => "Usage metrics could not be read",
            },
            refusal.reason(),
            kit,
        ),
        UsageContent::Report { buckets, report } => {
            if report_is_empty(report) {
                let msg = if state.range == MetricsRange::AllTime
                    && holds_anything(&report.across_buckets_and_untimed)
                {
                    "This usage was recorded before Shaman timed turns, so none of it can be charted."
                } else {
                    range_no_usage(state.range)
                };
                empty_card(msg, kit)
            } else {
                spending_report_view(window, buckets, report, styles)
            }
        }
    };

    col().w_full().gap(16.0).child(controls).child(body)
}

fn spending_report_view(
    window: &Window,
    buckets: &RangeBuckets,
    report: &UsageMetricsReport,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;

    let series = build_series(report, state.measure, state.kept_apart.as_ref());

    let chart_seg = SegmentedControl::new(
        &["Area", "Bars"],
        Some(match state.chart_style {
            ChartStyle::Area => 0,
            ChartStyle::Bars => 1,
        }),
    )
    .label("Chart style")
    .fit()
    .on_pick(|w: &mut Window, idx, _| {
        w.metrics.chart_style = if idx == 0 {
            ChartStyle::Area
        } else {
            ChartStyle::Bars
        };
    })
    .build(kit)
    .key("metrics-chart-style");

    let chart = match state.chart_style {
        ChartStyle::Area => trend_area_chart(
            buckets,
            &series,
            &state.hidden_series,
            state.selected_bucket,
            state.measure,
            218.0,
            styles,
        ),
        ChartStyle::Bars => stacked_bar_chart(
            buckets,
            &series,
            &state.hidden_series,
            state.selected_bucket,
            state.measure,
            218.0,
            styles,
        ),
    };

    // Interactive series filter pills right below the chart.
    let mut chips = row().w_full().flex_wrap().gap(6.0);
    for (idx, s) in series.iter().enumerate() {
        let hidden = state.hidden_series.contains(&s.id);
        let color = s.tone.color(&styles.charts);
        let series_id = s.id.clone();
        let figure = format_series_figure(state.measure, s.total);
        let chip = kit
            .interactive(
                row()
                    .px(9.0)
                    .py(4.0)
                    .radius(999.0)
                    .fill(if hidden { c.bg_base } else { c.layer_01 })
                    .border(
                        1.0,
                        if hidden {
                            c.border_muted
                        } else {
                            c.border_base
                        },
                    )
                    .gap(6.0)
                    .center_y()
                    .child(el().size(7.0, 7.0).radius(999.0).fill(if hidden {
                        color.alpha(0.25)
                    } else {
                        color
                    }))
                    .child(
                        text(s.label.clone())
                            .font(kit.ty.small_medium)
                            .color(if hidden { c.text_faint } else { c.text_base })
                            .nowrap(),
                    )
                    .child(
                        text(figure)
                            .font(kit.ty.mono)
                            .color(if hidden { c.text_faint } else { c.text_muted })
                            .nowrap(),
                    ),
            )
            .key(format!("metrics-series-{idx}"))
            .role("button")
            .label(format!(
                "{} {}",
                if hidden { "Show" } else { "Hide" },
                s.label
            ))
            .cursor(Cursor::Pointer)
            .help("Click to hide or show series")
            .on_press(move |w: &mut Window| w.toggle_metrics_series(series_id.clone()));
        chips = chips.child(chip);
    }

    let chart_panel = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    col()
                        .gap(1.0)
                        .child(
                            text(format!(
                                "{} by {} · {}",
                                measure_label(state.measure),
                                breakdown_label(state.breakdown).to_lowercase(),
                                buckets.span_caption()
                            ))
                            .font(kit.ty.small_medium)
                            .color(c.text_base),
                        )
                        .child(
                            text("Click any time point to inspect in the right pane")
                                .font(kit.ty.small)
                                .color(c.text_faint),
                        ),
                )
                .child(chart_seg),
        )
        .child(chart)
        .child(chips);

    let mut stack = col().w_full().gap(16.0).child(chart_panel);

    if !report.top_sessions.is_empty() {
        let mut ledger = col()
            .key("metrics-top-sessions")
            .w_full()
            .padding(16.0)
            .radius(kit.radius.lg)
            .fill(c.layer_01)
            .border(1.0, c.border_muted)
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .pb(4.0)
                    .child(
                        text("Most expensive sessions")
                            .font(kit.ty.ui_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(format!(
                            "Top {} in {}",
                            report.top_sessions.len(),
                            range_label(state.range).to_lowercase()
                        ))
                        .font(kit.ty.small)
                        .color(c.text_faint),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .pb(6.0)
                    .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                    .gap(10.0)
                    .child(
                        text("Session")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .grow(1.0),
                    )
                    .child(
                        text("Workspace")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .w(96.0),
                    )
                    .child(
                        text("Model")
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .w(124.0),
                    )
                    .child(text("Cost").font(kit.ty.small).color(c.text_faint).w(66.0)),
            );

        for (idx, s) in report.top_sessions.iter().enumerate() {
            let sid = s.session_id;
            let cost = format_figure(MetricsMeasure::Cost, Figure::from(s.cost));
            let title_text = if s.title.trim().is_empty() {
                sid.to_string()
            } else {
                s.title.clone()
            };
            ledger = ledger.child(
                kit.interactive(
                    row()
                        .w_full()
                        .py(5.0)
                        .px(4.0)
                        .radius(kit.radius.sm)
                        .gap(10.0)
                        .center_y()
                        .child(
                            text(title_text.clone())
                                .font(kit.ty.ui_compact)
                                .color(c.text_base)
                                .grow(1.0)
                                .truncate(),
                        )
                        .child(
                            text(s.workspace.clone())
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .w(96.0)
                                .truncate(),
                        )
                        .child(
                            text(s.model.as_deref().unwrap_or("—").to_owned())
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .w(124.0)
                                .truncate(),
                        )
                        .child(
                            text(cost)
                                .font(kit.ty.mono)
                                .color(c.text_base)
                                .w(66.0)
                                .nowrap(),
                        ),
                )
                .key(format!("metrics-session-{idx}"))
                .role("button")
                .label(format!("Open session {title_text}"))
                .cursor(Cursor::Pointer)
                .help("Open session")
                .on_press(move |w: &mut Window, tx: &mut Tx| w.open_metrics_session(sid, tx)),
            );
        }
        stack = stack.child(ledger);
    }

    stack
}

fn cadence_lens(window: &Window, machine: &Origin, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;

    let insights_cards = match state.insights_content(machine) {
        InsightsContent::Reading => loading_card("Reading insights…", kit),
        InsightsContent::Refused(refusal) => refused_card(
            match refusal {
                MetricsReadRefusal::Refused(_) => "The server refused the insights read",
                MetricsReadRefusal::Failed(_) => "Insights could not be read",
            },
            refusal.reason(),
            kit,
        ),
        InsightsContent::Report(kept) => cadence_insights_cards(window, kept, styles),
    };

    let ws_card = match state.workspaces_content(machine) {
        WorkspacesContent::Reading => loading_card("Reading workspaces…", kit),
        WorkspacesContent::Refused(refusal) => refused_card(
            match refusal {
                MetricsReadRefusal::Refused(_) => "The server refused the workspace read",
                MetricsReadRefusal::Failed(_) => "Workspaces could not be read",
            },
            refusal.reason(),
            kit,
        ),
        WorkspacesContent::Rows(rows) => workspaces_card(rows, state.range, styles),
    };

    col()
        .w_full()
        .gap(16.0)
        .child(insights_cards)
        .child(ws_card)
        .fill(c.bg_base)
}

fn cadence_insights_cards(window: &Window, kept: &KeptInsights, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;
    let report = &kept.report;

    let heatmap_body = if kept.heatmap.peak().2 == 0 {
        text(format!("No turns {}", range_within(state.range)))
            .font(kit.ty.small)
            .color(c.text_muted)
    } else {
        weekday_heatmap(&kept.heatmap, state.selected_heatmap, styles)
    };

    let heatmap_card = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("When you work")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text("Click any hour cell to inspect in the right pane")
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        )
        .child(heatmap_body);

    let t = &report.turns;
    let total_turns = t.completed + t.failed + t.interrupted;
    let mut turns_card = col()
        .key("metrics-turns")
        .w_full()
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(12.0);

    if total_turns == 0 {
        turns_card = turns_card
            .child(
                text("Turn duration distribution")
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(
                text(format!("No turns {}", range_within(state.range)))
                    .font(kit.ty.small)
                    .color(c.text_muted),
            );
    } else {
        let stats = match &t.durations {
            Some(d) => row()
                .gap(14.0)
                .child(
                    text(format!("Median {}", format_duration_ms(d.median_ms)))
                        .font(kit.ty.mono)
                        .color(c.text_base),
                )
                .child(
                    text(format!("p90 {}", format_duration_ms(d.p90_ms)))
                        .font(kit.ty.mono)
                        .color(c.text_muted),
                )
                .child(
                    text(format!("Longest {}", format_duration_ms(d.longest_ms)))
                        .font(kit.ty.mono)
                        .color(c.text_faint),
                ),
            None => row().child(
                text("No turn durations recorded")
                    .font(kit.ty.small)
                    .color(c.text_faint),
            ),
        };
        turns_card = turns_card.child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Turn duration distribution")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(stats),
        );
        if let Some(d) = &t.durations {
            turns_card = turns_card.child(turn_duration_histogram(
                d.bins,
                state.selected_duration_bin,
                96.0,
                styles,
            ));
        }
        turns_card = turns_card.child(
            row()
                .w_full()
                .pt(6.0)
                .gap(16.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                .child(
                    text(format!("✓ {} completed", grouped_count(t.completed)))
                        .font(kit.ty.small_medium)
                        .color(c.success.fg),
                )
                .child(
                    text(format!("✗ {} failed", grouped_count(t.failed)))
                        .font(kit.ty.small_medium)
                        .color(c.danger.fg),
                )
                .child(
                    text(format!("⊘ {} interrupted", grouped_count(t.interrupted)))
                        .font(kit.ty.small_medium)
                        .color(c.warning.fg),
                ),
        );
    }

    col()
        .w_full()
        .gap(16.0)
        .child(heatmap_card)
        .child(turns_card)
}

fn workspaces_card(rows: &[WorkspaceRow], range: MetricsRange, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;

    let mut card = col()
        .key("metrics-workspaces")
        .w_full()
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Workspaces by cost")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text("Click a workspace to isolate it on Spending")
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        );

    if rows.is_empty() {
        return card.child(
            text(format!("No work {}", range_within(range)))
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    }

    let max_cost = rows
        .first()
        .and_then(|r| r.aggregate.cost.amount)
        .map_or(0, Cost::nano_usd)
        .max(1);

    let mut list = col().w_full().gap(6.0);
    for (idx, ws) in rows.iter().enumerate() {
        let color = styles.charts.series_color(idx);
        let part = ws.aggregate.cost.amount.map_or(0, Cost::nano_usd);
        let frac = (part as f64 / max_cost as f64) as f32;
        let key = ws.key.clone();
        let label = ws.label.clone();
        let cost = stated_cost(ws.aggregate.cost);
        list = list.child(
            kit.interactive(
                row()
                    .w_full()
                    .px(6.0)
                    .py(4.0)
                    .radius(kit.radius.sm)
                    .center_y()
                    .gap(10.0)
                    .child(
                        text(label.clone())
                            .font(kit.ty.ui_compact)
                            .color(c.text_base)
                            .w(116.0)
                            .truncate(),
                    )
                    .child(
                        el().grow(1.0)
                            .min_w(0.0)
                            .child(share_bar(frac, 7.0, color, kit)),
                    )
                    .child(
                        text(format!("{} sessions", grouped_count(ws.aggregate.sessions)))
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .w(84.0)
                            .nowrap(),
                    )
                    .child(
                        text(cost)
                            .font(kit.ty.mono)
                            .color(c.text_base)
                            .w(68.0)
                            .nowrap(),
                    ),
            )
            .key(format!("metrics-workspace-{idx}"))
            .role("button")
            .label(format!("Isolate workspace {label}"))
            .cursor(Cursor::Pointer)
            .on_press(move |w: &mut Window| w.drill_metrics_workspace(key.clone())),
        );
    }

    card = card.child(list);
    card
}

fn reliability_lens(window: &Window, machine: &Origin, styles: &Styles) -> El {
    let kit = &styles.kit;
    match window.metrics.insights_content(machine) {
        InsightsContent::Reading => loading_card("Reading insights…", kit),
        InsightsContent::Refused(refusal) => refused_card(
            match refusal {
                MetricsReadRefusal::Refused(_) => "The server refused the insights read",
                MetricsReadRefusal::Failed(_) => "Insights could not be read",
            },
            refusal.reason(),
            kit,
        ),
        InsightsContent::Report(kept) => reliability_cards(window, &kept.report, styles),
    }
}

fn reliability_cards(window: &Window, report: &InsightsReport, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;
    let sort = state.tools_sort;

    let mut tools = report.tools.clone();
    match sort {
        ToolsSort::Uses => {
            tools.sort_by(|a, b| b.uses.cmp(&a.uses).then_with(|| b.failed.cmp(&a.failed)));
        }
        ToolsSort::Failures => {
            tools.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| b.uses.cmp(&a.uses)));
        }
    }
    let max_uses = tools.iter().map(|t| t.uses).max().unwrap_or(1).max(1) as f64;

    let mut tools_card = col()
        .key("metrics-tools")
        .w_full()
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .pb(4.0)
                .child(
                    text("Tools used & reliability")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    SegmentedControl::new(
                        &["Most used", "Most failed"],
                        Some(usize::from(sort == ToolsSort::Failures)),
                    )
                    .label("Sort tools")
                    .fit()
                    .on_pick(|w: &mut Window, idx, _| {
                        w.metrics.tools_sort = if idx == 0 {
                            ToolsSort::Uses
                        } else {
                            ToolsSort::Failures
                        };
                    })
                    .build(kit)
                    .key("metrics-tools-sort"),
                ),
        );

    if tools.is_empty() {
        tools_card = tools_card.child(
            text(format!("No tools used {}", range_within(state.range)))
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    } else {
        for (idx, t) in tools.iter().enumerate() {
            let label = tool_label(&t.tool);
            let fail_rate = (t.failed as f64 / t.uses.max(1) as f64) * 100.0;
            let bar_color = if t.failed > 0 && fail_rate >= 5.0 {
                c.warning.icon
            } else {
                styles.charts.series_color(0)
            };
            tools_card = tools_card.child(
                row()
                    .key(format!("metrics-tool-{idx}"))
                    .w_full()
                    .py(4.0)
                    .gap(10.0)
                    .center_y()
                    .child(
                        text(label)
                            .font(kit.ty.ui_compact)
                            .color(c.text_base)
                            .w(160.0)
                            .truncate(),
                    )
                    .child(el().grow(1.0).min_w(0.0).child(share_bar(
                        (t.uses as f64 / max_uses) as f32,
                        6.0,
                        bar_color,
                        kit,
                    )))
                    .child(
                        text(grouped_count(t.uses))
                            .font(kit.ty.mono)
                            .color(c.text_base)
                            .w(58.0)
                            .nowrap(),
                    )
                    .child(
                        text(format!(
                            "{} failed ({fail_rate:.1}%)",
                            grouped_count(t.failed)
                        ))
                        .font(kit.ty.mono)
                        .color(if t.failed > 0 {
                            c.danger.fg
                        } else {
                            c.text_faint
                        })
                        .w(128.0)
                        .nowrap(),
                    ),
            );
        }
    }

    // Approvals card.
    let app = &report.approvals;
    let accepted = app.accepted + app.accepted_for_session;
    let declined = app.declined + app.declined_and_interrupted;
    let undecided = app.waiting + app.expired;
    let mut approvals_card = col()
        .key("metrics-approvals")
        .grow(1.0)
        .min_w(0.0)
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(text("Approvals").font(kit.ty.ui_medium).color(c.text_base));

    if app.asked == 0 {
        approvals_card = approvals_card.child(
            text(format!("No approvals asked {}", range_within(state.range)))
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    } else {
        let mut bar = row()
            .w_full()
            .h(8.0)
            .radius(999.0)
            .clip_rounded(999.0)
            .gap(1.5);
        if accepted > 0 {
            bar = bar.child(el().grow(accepted as f32).h_full().fill(c.success.icon));
        }
        if declined > 0 {
            bar = bar.child(el().grow(declined as f32).h_full().fill(c.danger.icon));
        }
        if undecided > 0 {
            bar = bar.child(el().grow(undecided as f32).h_full().fill(c.warning.icon));
        }
        approvals_card = approvals_card
            .child(
                text(format!("{} asked", grouped_count(app.asked)))
                    .font(display_font(kit.ty.body_medium, 18.0, 22.0))
                    .color(c.text_base),
            )
            .child(bar)
            .child(
                col()
                    .gap(4.0)
                    .child(
                        text(format!(
                            "✓ {} accepted ({} for session)",
                            grouped_count(accepted),
                            grouped_count(app.accepted_for_session)
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    )
                    .child(
                        text(format!(
                            "✗ {} declined ({} interrupted turn)",
                            grouped_count(declined),
                            grouped_count(app.declined_and_interrupted)
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    )
                    .child(
                        text(format!("⧗ {} waiting or expired", grouped_count(undecided)))
                            .font(kit.ty.small)
                            .color(c.text_faint),
                    ),
            );
    }

    // Compactions card.
    let cmp = &report.compactions;
    let cmp_total = cmp.total();
    let cmp_failed = cmp.automatic.failed + cmp.manual.failed + cmp.scheduled.failed;
    let mut compactions_card = col()
        .key("metrics-compactions")
        .grow(1.0)
        .min_w(0.0)
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(
            text("Compactions")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );

    if cmp_total == 0 {
        compactions_card = compactions_card.child(
            text(format!("No compactions {}", range_within(state.range)))
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    } else {
        let heading = match cmp.freed {
            Some(freed) => format!(
                "{} {} · {}",
                grouped_count(cmp_total),
                if cmp_total == 1 {
                    "compaction"
                } else {
                    "compactions"
                },
                format_freed_share(freed)
            ),
            None => format!(
                "{} {}",
                grouped_count(cmp_total),
                if cmp_total == 1 {
                    "compaction"
                } else {
                    "compactions"
                }
            ),
        };
        compactions_card = compactions_card
            .child(
                text(heading)
                    .font(display_font(kit.ty.body_medium, 18.0, 22.0))
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                col()
                    .gap(4.0)
                    .child(
                        text(format!(
                            "Automatic (provider): {}",
                            grouped_count(cmp.automatic.total())
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    )
                    .child(
                        text(format!(
                            "Manual (requested): {}",
                            grouped_count(cmp.manual.total())
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    )
                    .child(
                        text(format!(
                            "Scheduled (ahead of cache lapse): {}",
                            grouped_count(cmp.scheduled.total())
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                    )
                    .child(
                        text(format!("Failed: {}", grouped_count(cmp_failed)))
                            .font(kit.ty.small)
                            .color(if cmp_failed > 0 {
                                c.danger.fg
                            } else {
                                c.text_faint
                            }),
                    ),
            );
    }

    col().w_full().gap(16.0).child(tools_card).child(
        row()
            .w_full()
            .gap(14.0)
            .child(approvals_card)
            .child(compactions_card),
    )
}

/// Renders the right-hand live Inspector (mounted inside the Aside pane while Metrics is open).
pub(crate) fn view_inspector(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;
    let machine = state.machine();

    let mut content = col().w_full().padding(14.0).pb(24.0).gap(16.0);
    // The main pane says why there is nothing to inspect.
    if window.model.why_metrics_not_allowed(machine).is_some() {
        return content.key("metrics-inspector");
    }

    let usage_report = match state.usage_content(machine) {
        UsageContent::Report { buckets, report } => Some((buckets, report)),
        _ => None,
    };
    let insights_report = match state.insights_content(machine) {
        InsightsContent::Report(kept) => Some(kept),
        _ => None,
    };

    // 1. Top Inspector block: Selected Bucket drill-down, Selected Heatmap Hour, or Period Summary.
    if let Some(sel) = state.selected_bucket
        && let Some((buckets, report)) = usage_report
        && let Some(bucket) = report.buckets.get(sel)
    {
        content = content.child(selected_bucket_inspector(
            buckets,
            report,
            sel,
            &bucket.total,
            state.measure,
            state.breakdown,
            state.kept_apart.as_ref(),
            styles,
        ));
    } else if let Some((d, h)) = state.selected_heatmap
        && let Some(kept) = insights_report
    {
        let cell = kept.heatmap.cells[d][h];
        content = content
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .center_y()
                    .child(
                        text("Inspecting hour")
                            .font(kit.ty.small_medium)
                            .color(c.text_accent),
                    )
                    .child(
                        text("Reset")
                            .key("metrics-inspector-reset")
                            .role("button")
                            .label("Reset inspection")
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .cursor(Cursor::Pointer)
                            .on_press(|w: &mut Window| w.metrics.selected_heatmap = None),
                    ),
            )
            .child(
                col()
                    .gap(4.0)
                    .child(
                        text(format!("{} {:02}:00–{:02}:00", DAY_NAMES[d], h, h + 1))
                            .font(kit.ty.body_medium)
                            .color(c.text_base),
                    )
                    .child(inspector_kv("Turns", grouped_count(cell.turns), kit))
                    .child(inspector_kv(
                        "Tokens",
                        cell.tokens.map_or_else(|| "—".to_owned(), compact_count),
                        kit,
                    ))
                    .child(inspector_kv("Cost", stated_cost(cell.cost), kit)),
            );
    } else if let Some((_, report)) = usage_report {
        let whole = if state.range == MetricsRange::AllTime {
            &report.across_buckets_and_untimed
        } else {
            &report.across_buckets.total
        };
        let before = report.comparison.as_ref().filter(|b| holds_usage(b));
        content = content.child(period_summary_inspector(
            window,
            whole,
            before,
            insights_report.map(|k| &k.report),
            kit,
        ));
    } else {
        content = content.child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Period summary")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        machine_label(window.metrics.machine()),
                        range_short_label(state.range)
                    ))
                    .font(kit.ty.small)
                    .color(c.text_faint),
                ),
        );
        match state.usage_content(machine) {
            UsageContent::Reading => {
                content = content.child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(Spinner::new().size(12.0).build(kit))
                        .child(text("Reading…").font(kit.ty.small).color(c.text_muted)),
                );
            }
            UsageContent::Refused(refusal) => {
                content = content.child(
                    text(refusal.reason().to_owned())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                );
            }
            UsageContent::Report { .. } => {}
        }
    }

    // 2. Interactive Share Donut Chart (Breakdown | Role).
    if let Some(donut_section) = share_donut_section(
        usage_report.map(|(_, r)| r),
        insights_report.map(|k| &k.report.delegation),
        window,
        styles,
    ) {
        content = content.child(donut_section);
    }

    // 3. Token mix ribbon (reads selected bucket when one is selected, else range total).
    if let Some((_, report)) = usage_report {
        let agg = state
            .selected_bucket
            .and_then(|sel| report.buckets.get(sel))
            .map(|b| &b.total)
            .unwrap_or_else(|| {
                if state.range == MetricsRange::AllTime {
                    &report.across_buckets_and_untimed
                } else {
                    &report.across_buckets.total
                }
            });
        if let Some(mix) = token_mix_strip(agg, styles) {
            content = content.child(
                col()
                    .w_full()
                    .pt(12.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                    .gap(6.0)
                    .child(
                        text("Token mix")
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(mix),
            );
        }
    }

    col()
        .key("metrics-inspector")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

#[allow(clippy::too_many_arguments)]
fn selected_bucket_inspector(
    buckets: &RangeBuckets,
    report: &UsageMetricsReport,
    sel: usize,
    total: &UsageMetricsAggregate,
    measure: MetricsMeasure,
    breakdown: UsageMetricsBreakdown,
    kept_apart: Option<&shaman_protocol::UsageMetricsKey>,
    styles: &Styles,
) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let series = build_series(report, measure, kept_apart);
    let sum: u64 = series
        .iter()
        .map(|s| s.figures.get(sel).map_or(0, |f| f.value))
        .sum::<u64>()
        .max(1);

    let mut breakdown_col = col()
        .w_full()
        .gap(8.0)
        .pt(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(
            text(format!(
                "Breakdown by {}",
                breakdown_label(breakdown).to_lowercase()
            ))
            .font(kit.ty.small_medium)
            .color(c.text_muted),
        );

    for s in &series {
        let fig = s.figures.get(sel).copied().unwrap_or_default();
        if !fig.is_measured && !fig.is_partial {
            continue;
        }
        let color = s.tone.color(&styles.charts);
        let frac = (fig.value as f64 / sum as f64) as f32;
        breakdown_col = breakdown_col.child(
            col()
                .w_full()
                .gap(3.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .gap(6.0)
                        .child(
                            row()
                                .gap(6.0)
                                .center_y()
                                .min_w(0.0)
                                .grow(1.0)
                                .child(el().size(7.0, 7.0).radius(2.0).fill(color))
                                .child(
                                    text(s.label.clone())
                                        .font(kit.ty.small)
                                        .color(c.text_base)
                                        .truncate(),
                                ),
                        )
                        .child(
                            text(format!(
                                "{} ({})",
                                format_series_figure(measure, fig),
                                share_label(fig.value, sum)
                            ))
                            .font(kit.ty.mono)
                            .color(c.text_muted)
                            .nowrap(),
                        ),
                )
                .child(share_bar(frac, 5.0, color, kit)),
        );
    }

    col()
        .key("metrics-inspector-bucket")
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Inspecting bucket")
                        .font(kit.ty.small_medium)
                        .color(c.text_accent),
                )
                .child(
                    text("Reset")
                        .key("metrics-inspector-reset")
                        .role("button")
                        .label("Reset inspection")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .cursor(Cursor::Pointer)
                        .on_press(|w: &mut Window| w.metrics.selected_bucket = None),
                ),
        )
        .child(
            col()
                .gap(2.0)
                .child(
                    text(buckets.full_label(sel))
                        .font(kit.ty.body_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} · {} tokens · {} sessions · {} turns",
                        stated_cost(total.cost),
                        compact_count(total.blended_tokens().unwrap_or(0)),
                        grouped_count(total.sessions),
                        grouped_count(total.turns),
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
                ),
        )
        .child(breakdown_col)
}

fn period_summary_inspector(
    window: &Window,
    whole: &UsageMetricsAggregate,
    before: Option<&UsageMetricsAggregate>,
    insights: Option<&InsightsReport>,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let range = window.metrics.range;

    let cost_delta = before.and_then(|b| {
        percent_change(
            value_of(MetricsMeasure::Cost, whole),
            value_of(MetricsMeasure::Cost, b),
        )
    });
    let tokens_delta = before.and_then(|b| {
        percent_change(
            value_of(MetricsMeasure::Tokens, whole),
            value_of(MetricsMeasure::Tokens, b),
        )
    });
    let turns_delta = before.and_then(|b| percent_change(whole.turns, b.turns));

    let cost_sub = match (
        whole.estimated_cost,
        before.and_then(|_| range_compared_with(range)),
    ) {
        (Some(est), Some(vs)) => format!("{} estimated · {vs}", compact_cost(est)),
        (Some(est), None) => format!("{} estimated", compact_cost(est)),
        (None, Some(vs)) => vs.to_owned(),
        (None, None) => String::new(),
    };

    let cache_share = whole.cache_read_share();
    let tokens_sub = match cache_share {
        Some(bp) => format!("{}% served from cache", (bp + 50) / 100),
        None => "No input tokens recorded".to_owned(),
    };

    let mut turns_parts = Vec::new();
    if whole.subagent_sessions > 0 {
        turns_parts.push(format!(
            "{} subagents",
            grouped_count(whole.subagent_sessions)
        ));
    }
    if whole.failed_turns > 0 {
        turns_parts.push(format!("{} failed", grouped_count(whole.failed_turns)));
    }
    if whole.interrupted_turns > 0 {
        turns_parts.push(format!(
            "{} interrupted",
            grouped_count(whole.interrupted_turns)
        ));
    }
    let turns_sub = turns_parts.join(" · ");

    let mut stack = col()
        .key("metrics-inspector-summary")
        .w_full()
        .gap(12.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Period summary")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        machine_label(window.metrics.machine()),
                        range_short_label(range)
                    ))
                    .font(kit.ty.small)
                    .color(c.text_faint),
                ),
        )
        .child(inspector_kpi(
            "Total cost",
            stated_cost(whole.cost),
            cost_delta.map(|(l, d)| (l, false, d)),
            cost_sub,
            kit,
        ))
        .child(inspector_kpi(
            "Blended tokens",
            compact_count(whole.blended_tokens().unwrap_or(0)),
            tokens_delta.map(|(l, d)| (l, true, d)),
            tokens_sub,
            kit,
        ))
        .child(inspector_kpi(
            "Sessions & turns",
            format!(
                "{} · {}",
                grouped_count(whole.sessions),
                grouped_count(whole.turns)
            ),
            turns_delta.map(|(l, d)| (l, true, d)),
            turns_sub,
            kit,
        ));

    // Cache savings callout card (populated once Insights arrives).
    if let Some(insights) = insights
        && let Some(saved_text) = format_estimated_saving(insights.cache.saving)
    {
        let cache_pts = cache_share
            .zip(before.and_then(UsageMetricsAggregate::cache_read_share))
            .map(|(now, prev)| points_change(now, prev));
        let net_negative = insights.cache.saving.nano_usd.is_some_and(|n| n < 0);
        let tone = if net_negative { &c.warning } else { &c.success };
        stack = stack.child(
            col()
                .key("metrics-cache-savings")
                .w_full()
                .padding(10.0)
                .radius(kit.radius.md)
                .fill(tone.bg)
                .border(1.0, tone.border)
                .gap(2.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .child(
                            text("Cache savings")
                                .font(kit.ty.small_medium)
                                .color(tone.fg),
                        )
                        .children(cache_pts.map(|(lbl, delta)| {
                            let pts_color = if delta < 0 {
                                c.danger.fg
                            } else if delta > 0 {
                                c.success.fg
                            } else {
                                c.text_muted
                            };
                            text(lbl).font(kit.ty.small_medium).color(pts_color)
                        })),
                )
                .child(text(saved_text).font(kit.ty.ui_medium).color(tone.fg)),
        );
    }

    stack
}

struct RingView {
    slices: Vec<(Color, f64)>,
    rows: Vec<RingLegendRow>,
    center_value: String,
    center_caption: String,
    footnote: Option<&'static str>,
}

struct RingLegendRow {
    color: Color,
    name: String,
    figure: String,
    share: String,
}

fn share_donut_section(
    usage: Option<&UsageMetricsReport>,
    delegation: Option<&DelegationInsights>,
    window: &Window,
    styles: &Styles,
) -> Option<El> {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.metrics;

    let has_usage = usage.is_some_and(|r| !report_is_empty(r));
    let has_delegation = delegation.is_some_and(|d| d.total().amount.is_some());
    if !has_usage && !has_delegation {
        return None;
    }

    let show_role = state.ring_delegation;
    let bd_label = breakdown_label(state.breakdown);
    let ring_toggle = SegmentedControl::new(&[bd_label, "Role"], Some(usize::from(show_role)))
        .label("Share breakdown")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            w.metrics.ring_delegation = idx == 1;
        })
        .build(kit)
        .key("metrics-ring-toggle");

    let ring = if show_role {
        if let Some(deleg) = delegation.filter(|_| has_delegation) {
            let total = deleg.total();
            let whole = total.amount.map_or(0, Cost::nano_usd).max(1);
            let subagents = [deleg.native_subagents, deleg.brokered_subagents]
                .into_iter()
                .sum();
            let entries = [
                ("Own sessions", deleg.own_sessions, SeriesTone::Palette(0)),
                ("Subagents", subagents, SeriesTone::Palette(1)),
                ("Sidekicks", deleg.sidekicks, SeriesTone::Palette(2)),
                ("Errands", deleg.errands, SeriesTone::Errands),
            ];
            let slices = entries
                .iter()
                .map(|(_, cost, tone)| {
                    (
                        tone.color(&styles.charts),
                        cost.amount.map_or(0, Cost::nano_usd) as f64,
                    )
                })
                .collect();
            let rows = entries
                .iter()
                .map(|(label, cost, tone)| {
                    let amt = cost.amount.map_or(0, Cost::nano_usd);
                    RingLegendRow {
                        color: tone.color(&styles.charts),
                        name: (*label).to_owned(),
                        figure: stated_cost(*cost),
                        share: share_label(amt, whole),
                    }
                })
                .collect();
            let own_amt = deleg.own_sessions.amount.map_or(0, Cost::nano_usd);
            Some(RingView {
                slices,
                rows,
                center_value: share_label(own_amt, whole),
                center_caption: "own".to_owned(),
                footnote: Some("A Claude session's native subagents are in its own cost."),
            })
        } else {
            None
        }
    } else if let Some(report) = usage.filter(|_| has_usage) {
        let series: Vec<Series> = build_series(report, state.measure, state.kept_apart.as_ref());
        let (values, whole, center): (Vec<Figure>, u64, String) = if let Some(sel) =
            state.selected_bucket
            && let Some(bucket) = report.buckets.get(sel)
        {
            let figs: Vec<Figure> = series
                .iter()
                .map(|s| s.figures.get(sel).copied().unwrap_or_default())
                .collect();
            let whole_fig = figure_of(state.measure, &bucket.total);
            let denom = if state.measure == MetricsMeasure::Sessions {
                bucket.total.sessions.max(1)
            } else {
                figs.iter().map(|f| f.value).sum::<u64>().max(1)
            };
            (figs, denom, format_figure(state.measure, whole_fig))
        } else {
            let figs: Vec<Figure> = series.iter().map(|s| s.total).collect();
            let whole_fig = figure_of(state.measure, &report.across_buckets.total);
            let denom = if state.measure == MetricsMeasure::Sessions {
                report.across_buckets.total.sessions.max(1)
            } else {
                figs.iter().map(|f| f.value).sum::<u64>().max(1)
            };
            (figs, denom, format_figure(state.measure, whole_fig))
        };

        let slices = series
            .iter()
            .zip(&values)
            .map(|(s, fig)| (s.tone.color(&styles.charts), fig.value as f64))
            .collect();
        let rows = series
            .iter()
            .zip(&values)
            .map(|(s, fig)| RingLegendRow {
                color: s.tone.color(&styles.charts),
                name: s.label.clone(),
                figure: format_series_figure(state.measure, *fig),
                share: if fig.is_measured {
                    share_label(fig.value, whole)
                } else {
                    "—".to_owned()
                },
            })
            .collect();
        let footnote = (state.measure == MetricsMeasure::Sessions)
            .then_some("A session can count under more than one key.");
        Some(RingView {
            slices,
            rows,
            center_value: center,
            center_caption: bd_label.to_lowercase(),
            footnote,
        })
    } else {
        None
    };

    let mut section = col()
        .key("metrics-share-section")
        .w_full()
        .pt(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Share").font(kit.ty.small_medium).color(c.text_muted))
                .child(ring_toggle),
        );

    let Some(ring) = ring else {
        let placeholder = if show_role {
            if state.is_reading_insights(state.machine()) {
                "Reading role breakdown…"
            } else {
                "No priced cost by role for this range."
            }
        } else {
            "No breakdown recorded for this range."
        };
        return Some(
            section.child(
                text(placeholder)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            ),
        );
    };

    let mut legend = col().w_full().gap(5.0);
    for row_item in ring.rows {
        legend = legend.child(
            row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(el().size(7.0, 7.0).radius(999.0).fill(row_item.color))
                .child(
                    text(row_item.name)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    text(row_item.figure)
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .nowrap(),
                )
                .child(
                    row().w(34.0).justify_end().child(
                        text(row_item.share)
                            .font(kit.ty.mono)
                            .color(c.text_faint)
                            .nowrap(),
                    ),
                ),
        );
    }

    section = section
        .child(row().w_full().justify_center().child(donut_chart(
            ring.slices,
            116.0,
            14.0,
            ring.center_value,
            ring.center_caption,
            kit,
        )))
        .child(legend);

    if let Some(note) = ring.footnote {
        section = section.child(text(note).font(kit.ty.small).color(c.text_faint).wrap());
    }

    Some(section)
}

fn inspector_kpi(
    label: &str,
    value: String,
    delta: Option<(String, bool, i64)>,
    sub: String,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut head = row().w_full().justify_between().center_y().child(
        text(label.to_owned())
            .font(kit.ty.small)
            .color(c.text_muted),
    );
    if let Some((dl, pos_good, raw)) = delta {
        head = head.child(delta_badge(dl, pos_good, raw, kit));
    }
    let mut card = col()
        .w_full()
        .pb(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .gap(2.0)
        .child(head)
        .child(
            text(value)
                .font(display_font(kit.ty.body_medium, 18.0, 22.0))
                .color(c.text_base),
        );
    if !sub.is_empty() {
        card = card.child(text(sub).font(kit.ty.small).color(c.text_faint).wrap());
    }
    card
}

fn inspector_kv(label: &str, value: String, kit: &Kit) -> El {
    row()
        .w_full()
        .justify_between()
        .py(3.0)
        .child(
            text(label.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(text(value).font(kit.ty.mono).color(kit.c.text_base))
}

fn loading_card(message: &str, kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key("metrics-loading")
        .w_full()
        .padding(24.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(8.0)
        .center_y()
        .child(Spinner::new().size(14.0).build(kit))
        .child(text(message.to_owned()).font(kit.ty.ui).color(c.text_muted))
}

fn empty_card(message: &str, kit: &Kit) -> El {
    let c = &kit.c;
    col()
        .key("metrics-empty")
        .w_full()
        .padding(24.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(
            text(message.to_owned())
                .font(kit.ty.ui)
                .color(c.text_muted)
                .wrap(),
        )
}

/// What stands in every lens's place where the Remote does not let this side read its metrics, kept figures among what
/// it takes away.
fn not_allowed_card(why: &str, kit: &Kit) -> El {
    let c = &kit.c;
    row()
        .key("metrics-not-allowed")
        .role("status")
        .live_region(rune::LiveRegion::Polite)
        .w_full()
        .padding(20.0)
        .gap(10.0)
        .center_y()
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .child(rune::icon(kit.glyph.lock, 14.0).color(c.icon_muted))
        .child(
            text(why.to_owned())
                .key("metrics-not-allowed-text")
                .font(kit.ty.ui)
                .color(c.text_muted)
                .wrap()
                .min_w(0.0),
        )
}

fn refused_card(heading: &str, reason: &str, kit: &Kit) -> El {
    let c = &kit.c;
    col()
        .key("metrics-error")
        .w_full()
        .padding(20.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.danger.border)
        .gap(8.0)
        .child(
            text(heading.to_owned())
                .font(kit.ty.ui_medium)
                .color(c.danger.fg),
        )
        .child(
            text(reason.to_owned())
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
        .child(
            row().pt(4.0).child(
                Button::new("Try again")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(Window::refresh_metrics)
                    .build(kit)
                    .key("metrics-retry"),
            ),
        )
}
