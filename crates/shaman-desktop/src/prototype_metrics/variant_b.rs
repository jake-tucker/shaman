//! Variant B — "Workbench split":
//!
//! Uses Shaman Desktop's native three-pane model: Sidebar stays on the left, the main pane
//! hosts focused analytical lenses (`Spending & usage`, `Activity & cadence`, `Reliability &
//! tools`) with spacious charts and tables, and the right Aside pane becomes a live Context
//! & Drill-Down Inspector that responds immediately when you click a chart bucket, heatmap
//! cell, or series.

use rune::{Cursor, El, ScrollSpec, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl};

use crate::theme::Styles;
use crate::window::Window;

use super::charts::{
    delta_badge, donut_chart, share_bar, stacked_bar_chart, token_mix_strip, trend_area_chart,
    turn_duration_histogram, weekday_heatmap,
};
use super::data::{
    DAY_NAMES, MetricsBreakdown, MetricsDataset, MetricsMeasure, MetricsRange, ModelViewMode,
    ToolsSort, format_count, format_delta_pct, format_delta_pts, format_measure, format_tokens_m,
    format_usd,
};
use super::{ChartStyle, WorkbenchLens, outlook_label};

/// Main pane of Variant B (`Workbench split`).
pub(crate) fn view_main(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    // Top lens bar + range picker.
    let lens_labels: Vec<&str> = WorkbenchLens::ALL.iter().map(|l| l.label()).collect();
    let lens_tabs = SegmentedControl::new(&lens_labels, Some(state.workbench_lens.index()))
        .as_tabs()
        .label("Metrics lens")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&lens) = WorkbenchLens::ALL.get(idx) {
                w.prototype_metrics.workbench_lens = lens;
            }
        })
        .build(kit);

    let range_labels: Vec<&str> = MetricsRange::ALL.iter().map(|r| r.short_label()).collect();
    let range_seg = SegmentedControl::new(&range_labels, Some(state.range.index()))
        .label("Time range")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&r) = MetricsRange::ALL.get(idx) {
                w.prototype_metrics.set_range(r);
            }
        })
        .build(kit);

    let toolbar = row()
        .w_full()
        .px(20.0)
        .py(11.0)
        .justify_between()
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(lens_tabs)
        .child(
            row().gap(8.0).center_y().child(range_seg).child(
                Button::new("Done")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| w.prototype_metrics.close())
                    .build(kit),
            ),
        );

    let lens_body = match state.workbench_lens {
        WorkbenchLens::Spending => spending_lens(window, data, styles),
        WorkbenchLens::Cadence => cadence_lens(window, data, styles),
        WorkbenchLens::Reliability => reliability_lens(window, data, styles),
    };

    col()
        .key("prototype-variant-b-main")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .child(toolbar)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    col()
                        .w_full()
                        .px(20.0)
                        .pt(18.0)
                        .pb(76.0)
                        .gap(18.0)
                        .child(lens_body),
                ),
        )
}

fn spending_lens(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    // Filter row: Measure + Breakdown + Selected/Actual + Area/Bars toggle.
    let measure_labels: Vec<&str> = MetricsMeasure::ALL.iter().map(|m| m.label()).collect();
    let measure_seg = SegmentedControl::new(&measure_labels, Some(state.measure.index()))
        .label("Measure")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&m) = MetricsMeasure::ALL.get(idx) {
                w.prototype_metrics.set_measure(m);
            }
        })
        .build(kit);

    let bd_labels: Vec<&str> = MetricsBreakdown::ALL.iter().map(|b| b.label()).collect();
    let bd_seg = SegmentedControl::new(&bd_labels, Some(state.breakdown.index()))
        .label("Breakdown")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&b) = MetricsBreakdown::ALL.get(idx) {
                w.prototype_metrics.set_breakdown(b);
            }
        })
        .build(kit);

    let chart_seg = SegmentedControl::new(
        &["Area", "Bars"],
        Some(match state.workbench_chart {
            ChartStyle::Area => 0,
            ChartStyle::Bars => 1,
        }),
    )
    .label("Chart style")
    .fit()
    .on_pick(|w: &mut Window, idx, _| {
        w.prototype_metrics.workbench_chart = if idx == 0 {
            ChartStyle::Area
        } else {
            ChartStyle::Bars
        };
    })
    .build(kit);

    let controls = row()
        .w_full()
        .justify_between()
        .center_y()
        .flex_wrap()
        .gap(8.0)
        .child(measure_seg)
        .child(row().gap(8.0).center_y().child(bd_seg).children(
            (state.breakdown == MetricsBreakdown::Model).then(|| {
                let mv_labels: Vec<&str> = ModelViewMode::ALL.iter().map(|v| v.label()).collect();
                SegmentedControl::new(&mv_labels, Some(state.model_view.index()))
                    .label("Model view")
                    .fit()
                    .on_pick(|w: &mut Window, idx, _| {
                        if let Some(&v) = ModelViewMode::ALL.get(idx) {
                            w.prototype_metrics.set_model_view(v);
                        }
                    })
                    .build(kit)
            }),
        ));

    // Chart canvas.
    let chart = match state.workbench_chart {
        ChartStyle::Area => trend_area_chart(
            data,
            &state.hidden_series,
            state.selected_bucket,
            218.0,
            styles,
        ),
        ChartStyle::Bars => stacked_bar_chart(
            data,
            &state.hidden_series,
            state.selected_bucket,
            218.0,
            styles,
        ),
    };

    // Interactive series filter pills right beneath the chart.
    let mut chips = row().w_full().flex_wrap().gap(6.0);
    for (idx, s) in data.series.iter().enumerate() {
        let hidden = state.hidden_series.contains(&idx);
        let color = s.tone.color(&styles.charts);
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
                        text(s.label.to_owned())
                            .font(kit.ty.small_medium)
                            .color(if hidden { c.text_faint } else { c.text_base })
                            .nowrap(),
                    )
                    .child(
                        text(format_measure(data.measure, s.total, s.is_partial))
                            .font(kit.ty.mono)
                            .color(if hidden { c.text_faint } else { c.text_muted })
                            .nowrap(),
                    ),
            )
            .cursor(Cursor::Pointer)
            .help("Click to hide or show series")
            .on_press(move |w: &mut Window| w.prototype_metrics.toggle_series(idx));
        chips = chips.child(chip);
    }

    // Chart surface frame with Area/Bars toggle inside the chart header.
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
                                data.measure.label(),
                                data.breakdown.label().to_lowercase(),
                                data.range.date_span()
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

    // Full-width Top Sessions ledger table.
    let mut ledger = col()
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
                        data.top_sessions.len(),
                        data.range.label().to_lowercase()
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
                        .w(84.0),
                )
                .child(
                    text("Model")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .w(112.0),
                )
                .child(text("Turns").font(kit.ty.small).color(c.text_faint).w(44.0))
                .child(text("Cost").font(kit.ty.small).color(c.text_faint).w(58.0)),
        );

    for s in &data.top_sessions {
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
                        text(s.title.to_owned())
                            .font(kit.ty.ui_compact)
                            .color(c.text_base)
                            .grow(1.0)
                            .truncate(),
                    )
                    .child(
                        text(s.workspace.to_owned())
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .w(84.0)
                            .truncate(),
                    )
                    .child(
                        text(s.model.to_owned())
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .w(112.0)
                            .truncate(),
                    )
                    .child(
                        text(format!("{}", s.turns))
                            .font(kit.ty.mono)
                            .color(c.text_faint)
                            .w(44.0),
                    )
                    .child(
                        text(format_measure(
                            MetricsMeasure::Cost,
                            s.cost_usd,
                            s.is_partial,
                        ))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(58.0),
                    ),
            )
            .cursor(Cursor::Pointer),
        );
    }

    col()
        .w_full()
        .gap(16.0)
        .child(controls)
        .child(chart_panel)
        .child(ledger)
}

fn cadence_lens(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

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
                    text("Click any hour cell to inspect in right pane →")
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        )
        .child(weekday_heatmap(
            &data.heatmap,
            data.heatmap_peak,
            state.selected_heatmap,
            4.0,
            22.0,
            styles,
        ));

    let t = &data.turns;
    let turns_card = col()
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
                    text("Turn duration distribution")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    row()
                        .gap(14.0)
                        .child(
                            text(format!("Median {}", t.median))
                                .font(kit.ty.mono)
                                .color(c.text_base),
                        )
                        .child(
                            text(format!("p90 {}", t.p90))
                                .font(kit.ty.mono)
                                .color(c.text_muted),
                        )
                        .child(
                            text(format!("Longest {}", t.longest))
                                .font(kit.ty.mono)
                                .color(c.text_faint),
                        ),
                ),
        )
        .child(turn_duration_histogram(
            t.bins,
            state.selected_duration_bin,
            96.0,
            styles,
        ))
        .child(
            row()
                .w_full()
                .pt(6.0)
                .gap(16.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
                .child(
                    text(format!("✓ {} completed", format_count(t.completed)))
                        .font(kit.ty.small_medium)
                        .color(c.success.fg),
                )
                .child(
                    text(format!("✗ {} failed", format_count(t.failed)))
                        .font(kit.ty.small_medium)
                        .color(c.danger.fg),
                )
                .child(
                    text(format!("⊘ {} interrupted", format_count(t.interrupted)))
                        .font(kit.ty.small_medium)
                        .color(c.warning.fg),
                ),
        );

    let max_ws = data
        .workspaces
        .first()
        .map(|w| w.cost_usd)
        .unwrap_or(1.0)
        .max(0.01);
    let mut ws_rows = col().w_full().gap(8.0);
    for ws in &data.workspaces {
        ws_rows = ws_rows.child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(
                    text(ws.name.to_owned())
                        .font(kit.ty.ui_compact)
                        .color(c.text_base)
                        .w(96.0),
                )
                .child(el().grow(1.0).min_w(0.0).child(share_bar(
                    ws.cost_usd / max_ws,
                    7.0,
                    ws.tone.color(&styles.charts),
                    kit,
                )))
                .child(
                    text(format!("{} sessions", ws.sessions))
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .w(76.0),
                )
                .child(
                    text(format_usd(ws.cost_usd))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(60.0),
                ),
        );
    }

    let ws_card = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(
            text("Workspaces by cost")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(ws_rows);

    col()
        .w_full()
        .gap(16.0)
        .child(heatmap_card)
        .child(turns_card)
        .child(ws_card)
}

fn reliability_lens(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let sort = window.prototype_metrics.tools_sort;

    let mut tools = data.tools.clone();
    if sort == ToolsSort::Failures {
        tools.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| b.uses.cmp(&a.uses)));
    }
    let max_uses = tools.iter().map(|t| t.uses).max().unwrap_or(1).max(1) as f32;

    let mut tools_list = col()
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
                        Some(if sort == ToolsSort::Uses { 0 } else { 1 }),
                    )
                    .label("Sort tools")
                    .fit()
                    .on_pick(|w: &mut Window, idx, _| {
                        w.prototype_metrics.tools_sort = if idx == 0 {
                            ToolsSort::Uses
                        } else {
                            ToolsSort::Failures
                        };
                    })
                    .build(kit),
                ),
        );

    for t in &tools {
        let label = match t.server {
            Some(srv) => format!("{srv} · {}", t.name),
            None => t.name.to_owned(),
        };
        let fail_rate = (t.failed as f32 / t.uses.max(1) as f32) * 100.0;
        tools_list = tools_list.child(
            row()
                .w_full()
                .py(4.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(label)
                        .font(kit.ty.ui_compact)
                        .color(c.text_base)
                        .w(150.0)
                        .truncate(),
                )
                .child(el().grow(1.0).min_w(0.0).child(share_bar(
                    t.uses as f32 / max_uses,
                    6.0,
                    if t.failed > 10 {
                        c.warning.icon
                    } else {
                        styles.charts.series_color(0)
                    },
                    kit,
                )))
                .child(
                    text(format_count(t.uses))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(54.0),
                )
                .child(
                    text(format!("{} failed ({fail_rate:.1}%)", t.failed))
                        .font(kit.ty.mono)
                        .color(if t.failed > 0 {
                            c.danger.fg
                        } else {
                            c.text_faint
                        })
                        .w(124.0),
                ),
        );
    }

    // Approvals & Compactions side-by-side cards.
    let app = &data.approvals;
    let accepted = app.accepted + app.accepted_for_session;
    let declined = app.declined + app.declined_and_interrupted;
    let approvals_card = col()
        .grow(1.0)
        .min_w(0.0)
        .padding(16.0)
        .radius(kit.radius.lg)
        .fill(c.layer_01)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(text("Approvals").font(kit.ty.ui_medium).color(c.text_base))
        .child(
            text(format!("{} asked", format_count(app.asked)))
                .font(super::display_font(kit.ty.body_medium, 18.0, 22.0))
                .color(c.text_base),
        )
        .child(
            row()
                .w_full()
                .h(8.0)
                .radius(999.0)
                .clip_rounded(999.0)
                .gap(1.5)
                .child(el().grow(accepted as f32).h_full().fill(c.success.icon))
                .child(el().grow(declined as f32).h_full().fill(c.danger.icon))
                .child(
                    el().grow(app.waiting_or_expired as f32)
                        .h_full()
                        .fill(c.warning.icon),
                ),
        )
        .child(
            col()
                .gap(4.0)
                .child(
                    text(format!(
                        "✓ {accepted} accepted ({} for session)",
                        app.accepted_for_session
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                )
                .child(
                    text(format!(
                        "✗ {declined} declined ({} interrupted turn)",
                        app.declined_and_interrupted
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                )
                .child(
                    text(format!("⧗ {} waiting or expired", app.waiting_or_expired))
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        );

    let cmp = &data.compactions;
    let compactions_card = col()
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
        )
        .child(
            text(format!(
                "{} compactions · {}% freed",
                cmp.total, cmp.freed_pct
            ))
            .font(super::display_font(kit.ty.body_medium, 18.0, 22.0))
            .color(c.text_base),
        )
        .child(
            col()
                .gap(4.0)
                .child(
                    text(format!("Automatic (provider): {}", cmp.automatic))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .child(
                    text(format!("Manual (requested): {}", cmp.manual))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .child(
                    text(format!(
                        "Scheduled (ahead of cache lapse): {}",
                        cmp.scheduled
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                )
                .child(
                    text(format!("Failed: {}", cmp.failed))
                        .font(kit.ty.small)
                        .color(if cmp.failed > 0 {
                            c.danger.fg
                        } else {
                            c.text_faint
                        }),
                ),
        );

    col().w_full().gap(16.0).child(tools_list).child(
        row()
            .w_full()
            .gap(14.0)
            .child(approvals_card)
            .child(compactions_card),
    )
}

/// Right-hand Inspector pane (replaces Aside in Variant B) — pivots live between Period Summary,
/// Selected Bucket drill-down, or Selected Heatmap Cell drill-down!
pub(crate) fn view_inspector(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    let mut content = col().w_full().padding(14.0).pb(76.0).gap(16.0);

    // Header showing Inspector mode.
    if let Some(sel) = state.selected_bucket
        && let Some(bucket) = data.buckets.get(sel)
    {
        content = content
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
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .cursor(Cursor::Pointer)
                            .on_press(|w: &mut Window| w.prototype_metrics.selected_bucket = None),
                    ),
            )
            .child(
                col()
                    .gap(2.0)
                    .child(
                        text(bucket.full_label.clone())
                            .font(kit.ty.body_medium)
                            .color(c.text_base),
                    )
                    .child(
                        text(format!(
                            "{} · {} · {} sessions · {} turns",
                            format_usd(bucket.cost_usd),
                            format_tokens_m(bucket.tokens_m),
                            bucket.sessions,
                            bucket.turns
                        ))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                    ),
            );

        // Per-series breakdown for this exact bucket.
        let sum: f32 = data
            .series
            .iter()
            .map(|s| s.values.get(sel).copied().unwrap_or(0.0))
            .sum::<f32>()
            .max(0.001);
        let mut breakdown = col()
            .w_full()
            .gap(8.0)
            .pt(6.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted);
        breakdown = breakdown.child(
            text(format!(
                "Breakdown by {}",
                data.breakdown.label().to_lowercase()
            ))
            .font(kit.ty.small_medium)
            .color(c.text_muted),
        );
        for s in &data.series {
            let val = s.values.get(sel).copied().unwrap_or(0.0);
            let pct = (val / sum) * 100.0;
            let color = s.tone.color(&styles.charts);
            breakdown = breakdown.child(
                col()
                    .w_full()
                    .gap(3.0)
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .child(
                                row()
                                    .gap(6.0)
                                    .center_y()
                                    .child(el().size(7.0, 7.0).radius(2.0).fill(color))
                                    .child(
                                        text(s.label.to_owned())
                                            .font(kit.ty.small)
                                            .color(c.text_base),
                                    ),
                            )
                            .child(
                                text(format!(
                                    "{} ({pct:.0}%)",
                                    format_measure(data.measure, val, s.is_partial)
                                ))
                                .font(kit.ty.mono)
                                .color(c.text_muted),
                            ),
                    )
                    .child(share_bar(val / sum, 5.0, color, kit)),
            );
        }
        content = content.child(breakdown);
    } else if let Some((d, h)) = state.selected_heatmap {
        let cell = data.heatmap[d][h];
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
                            .font(kit.ty.small)
                            .color(c.text_muted)
                            .cursor(Cursor::Pointer)
                            .on_press(|w: &mut Window| w.prototype_metrics.selected_heatmap = None),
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
                    .child(inspector_kv("Turns", format_count(cell.turns), kit))
                    .child(inspector_kv(
                        "Tokens",
                        format!("{}K", format_count(cell.tokens_k)),
                        kit,
                    ))
                    .child(inspector_kv("Cost", format_usd(cell.cost_usd), kit)),
            );
    } else {
        // Default: Period Summary Inspector!
        let h = &data.headline;
        content = content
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
                            outlook_label(window),
                            data.range.short_label()
                        ))
                        .font(kit.ty.small)
                        .color(c.text_faint),
                    ),
            )
            .child(inspector_kpi(
                "Total cost",
                format_usd(h.cost_usd),
                h.cost_delta_pct.map(|d| (format_delta_pct(d), false, d)),
                format!("{} estimated", format_usd(h.estimated_usd)),
                kit,
            ))
            .child(inspector_kpi(
                "Blended tokens",
                format_tokens_m(h.tokens_m),
                h.tokens_delta_pct.map(|d| (format_delta_pct(d), true, d)),
                format!("{}% served from cache", h.cache_share_pct),
                kit,
            ))
            .child(inspector_kpi(
                "Sessions & turns",
                format!("{} · {}", format_count(h.sessions), format_count(h.turns)),
                h.turns_delta_pct.map(|d| (format_delta_pct(d), true, d)),
                format!("{} subagents · {} failed", h.subagents, h.failed_turns),
                kit,
            ))
            .child(
                col()
                    .w_full()
                    .padding(10.0)
                    .radius(kit.radius.md)
                    .fill(c.success.bg)
                    .border(1.0, c.success.border)
                    .gap(2.0)
                    .child(
                        row()
                            .justify_between()
                            .child(
                                text("Cache savings")
                                    .font(kit.ty.small_medium)
                                    .color(c.success.fg),
                            )
                            .children(h.cache_delta_pts.map(|d| {
                                text(format_delta_pts(d))
                                    .font(kit.ty.small_medium)
                                    .color(c.success.fg)
                            })),
                    )
                    .child(
                        text(format!("≈ {} saved (est.)", format_usd(h.cache_saved_usd)))
                            .font(kit.ty.ui_medium)
                            .color(c.success.fg),
                    ),
            );
    }

    // Persistent interactive Breakdown / Delegation Donut Ring + Token Mix in Inspector.
    let show_delegation = state.workbench_ring_delegation;
    let bd_label = data.breakdown.label();
    let ring_toggle =
        SegmentedControl::new(&[bd_label, "Role"], Some(usize::from(show_delegation)))
            .label("Share breakdown")
            .fit()
            .on_pick(|w: &mut Window, idx, _| {
                w.prototype_metrics.workbench_ring_delegation = idx == 1;
            })
            .build(kit);

    type InspectorRingData = (
        Vec<(rune::Color, f32)>,
        Vec<(rune::Color, String, String, String)>,
        String,
        String,
    );
    let (ring_slices, ring_rows, center_val, center_cap): InspectorRingData = if show_delegation {
        let sl = data
            .delegation
            .iter()
            .map(|d| (d.tone.color(&styles.charts), d.share_pct))
            .collect();
        let rs = data
            .delegation
            .iter()
            .map(|d| {
                (
                    d.tone.color(&styles.charts),
                    d.label.to_owned(),
                    format_usd(d.cost_usd),
                    format!("{:.0}%", d.share_pct),
                )
            })
            .collect();
        (sl, rs, "58%".to_owned(), "own".to_owned())
    } else if let Some(sel) = state.selected_bucket {
        let sum: f32 = data
            .series
            .iter()
            .map(|s| s.values.get(sel).copied().unwrap_or(0.0))
            .sum::<f32>()
            .max(0.001);
        let sl = data
            .series
            .iter()
            .map(|s| {
                (
                    s.tone.color(&styles.charts),
                    s.values.get(sel).copied().unwrap_or(0.0),
                )
            })
            .collect();
        let rs = data
            .series
            .iter()
            .take(5)
            .map(|s| {
                let v = s.values.get(sel).copied().unwrap_or(0.0);
                let pct = (v / sum) * 100.0;
                (
                    s.tone.color(&styles.charts),
                    s.label.to_owned(),
                    format_measure(data.measure, v, s.is_partial),
                    format!("{pct:.0}%"),
                )
            })
            .collect();
        (
            sl,
            rs,
            format_measure(data.measure, sum, false),
            bd_label.to_lowercase(),
        )
    } else {
        let sl = data
            .series
            .iter()
            .map(|s| (s.tone.color(&styles.charts), s.share_pct))
            .collect();
        let rs = data
            .series
            .iter()
            .take(5)
            .map(|s| {
                (
                    s.tone.color(&styles.charts),
                    s.label.to_owned(),
                    format_measure(data.measure, s.total, s.is_partial),
                    format!("{:.0}%", s.share_pct),
                )
            })
            .collect();
        let total_text = match data.measure {
            MetricsMeasure::Cost => format_usd(data.headline.cost_usd),
            MetricsMeasure::Tokens => format_tokens_m(data.headline.tokens_m),
            MetricsMeasure::Sessions => format_count(data.headline.sessions),
        };
        (sl, rs, total_text, bd_label.to_lowercase())
    };

    let mut ring_legend = col().w_full().gap(5.0);
    for (color, name, figure, pct) in ring_rows {
        ring_legend = ring_legend.child(
            row()
                .w_full()
                .center_y()
                .gap(6.0)
                .child(el().size(7.0, 7.0).radius(999.0).fill(color))
                .child(
                    text(name)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .grow(1.0)
                        .truncate(),
                )
                .child(text(figure).font(kit.ty.mono).color(c.text_muted).nowrap())
                .child(
                    row()
                        .w(30.0)
                        .justify_end()
                        .child(text(pct).font(kit.ty.mono).color(c.text_faint).nowrap()),
                ),
        );
    }

    content = content
        .child(
            col()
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
                )
                .child(row().w_full().justify_center().child(donut_chart(
                    ring_slices,
                    116.0,
                    14.0,
                    center_val,
                    center_cap,
                    kit,
                )))
                .child(ring_legend),
        )
        .child(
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
                .child(token_mix_strip(&data.token_mix, true, styles)),
        );

    col()
        .key("prototype-variant-b-inspector")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn inspector_kpi(
    label: &str,
    value: String,
    delta: Option<(String, bool, i32)>,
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
    col()
        .w_full()
        .pb(10.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .gap(2.0)
        .child(head)
        .child(
            text(value)
                .font(super::display_font(kit.ty.body_medium, 18.0, 22.0))
                .color(c.text_base),
        )
        .child(text(sub).font(kit.ty.small).color(c.text_faint))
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
