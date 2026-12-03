//! Variant A — "Workspace canvas":
//!
//! Main-pane continuous editorial scroll matching Shaman Desktop's flat, hairline-separated
//! aesthetic (zero heavy card boxes). Everything for a time range lives on one unified vertical
//! canvas — 5-column KPI strip, full-width stacked bar chart with inline series breakdown and
//! token mix ribbon, and a balanced two-column operational insights grid underneath.

use rune::{Cursor, El, ScrollSpec, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl};

use crate::theme::Styles;
use crate::window::Window;

use super::charts::{
    bucket_value, delta_badge, share_bar, stacked_bar_chart, token_mix_strip,
    turn_duration_histogram, weekday_heatmap,
};
use super::data::{
    MetricsBreakdown, MetricsDataset, MetricsMeasure, MetricsRange, ModelViewMode, ToolsSort,
    format_count, format_delta_pct, format_delta_pts, format_measure, format_tokens_m, format_usd,
};
use super::outlook_label;

/// Renders Variant A (`Workspace canvas`) inside the main pane.
pub(crate) fn view(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    // Top sticky control header bar.
    let range_labels: Vec<&str> = MetricsRange::ALL.iter().map(|r| r.label()).collect();
    let range_seg = SegmentedControl::new(&range_labels, Some(state.range.index()))
        .label("Time range")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&r) = MetricsRange::ALL.get(idx) {
                w.prototype_metrics.set_range(r);
            }
        })
        .build(kit);

    let header = row()
        .w_full()
        .px(28.0)
        .py(14.0)
        .justify_between()
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            row()
                .gap(10.0)
                .center_y()
                .child(
                    text("Usage metrics")
                        .font(kit.ty.body_medium)
                        .color(c.text_base),
                )
                .child(
                    row().px(7.0).py(2.0).radius(999.0).fill(c.layer_02).child(
                        text(outlook_label(window))
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    ),
                )
                .child(
                    text(data.range.date_span())
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(range_seg)
                .child(
                    Button::new("Refresh")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.prototype_metrics.refresh_count += 1;
                        })
                        .build(kit),
                )
                .child(
                    Button::new("Back to session")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| {
                            w.prototype_metrics.close();
                        })
                        .build(kit),
                ),
        );

    // Scrollable editorial report body.
    let mut body = col()
        .w_full()
        .max_w(1080.0)
        .px(28.0)
        .pt(20.0)
        .pb(76.0) // clearance for floating prototype switcher
        .gap(24.0);

    if let Some(note) = data.headline.untimed_note {
        body = body.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .child(text(note).font(kit.ty.small).color(c.text_muted)),
        );
    }

    // 1. Flat 5-column KPI strip separated by vertical hairlines.
    body = body.child(kpi_strip(data, kit));

    // 2. Primary chart section with inline Measure / Breakdown / Model-view pills.
    body = body.child(chart_section(window, data, styles));

    // 3. Flat hairline divider into Insights.
    body = body.child(
        row()
            .w_full()
            .pt(4.0)
            .pb(2.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
            .justify_between()
            .center_y()
            .child(
                text("Operational insights")
                    .font(kit.ty.body_medium)
                    .color(c.text_base),
            )
            .child(
                text("How sessions ran across the selected range")
                    .font(kit.ty.small)
                    .color(c.text_faint),
            ),
    );

    // 4. Two-column editorial insights layout.
    let left_col = col()
        .grow(1.05)
        .min_w(0.0)
        .gap(22.0)
        .child(section_block(
            "When you work",
            Some("Turns by weekday and local hour"),
            weekday_heatmap(
                &data.heatmap,
                data.heatmap_peak,
                state.selected_heatmap,
                3.0,
                16.0,
                styles,
            ),
            kit,
        ))
        .child(turns_section(data, state.selected_duration_bin, styles))
        .child(telemetry_trio(data, kit));

    let right_col = col()
        .grow(0.95)
        .min_w(0.0)
        .gap(22.0)
        .child(top_sessions_section(data, kit))
        .child(workspaces_section(data, styles))
        .child(delegation_section(data, styles))
        .child(tools_section(data, state.tools_sort, kit));

    body = body.child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(32.0)
            .child(left_col)
            .child(right_col),
    );

    col()
        .key("prototype-variant-a")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .child(header)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(body),
        )
}

fn kpi_strip(data: &MetricsDataset, kit: &Kit) -> El {
    let h = &data.headline;
    let c = &kit.c;
    let cmp = data.range.compared_with();

    let cell = |label: &str,
                value: String,
                delta: Option<(String, bool, i32)>,
                sub: Option<String>,
                first: bool| {
        let mut col_el = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(4.0)
            .pl(if first { 0.0 } else { 18.0 })
            .pr(12.0);
        if !first {
            col_el = col_el.border_sides([0.0, 0.0, 0.0, 1.0], c.border_muted);
        }
        let mut head_row = row().gap(8.0).center_y().child(
            text(label.to_owned())
                .font(kit.ty.small)
                .color(c.text_muted)
                .nowrap(),
        );
        if let Some((dl, pos_good, raw)) = delta {
            head_row = head_row.child(delta_badge(dl, pos_good, raw, kit));
        }
        col_el = col_el.child(head_row).child(
            text(value)
                .font(super::display_font(kit.ty.body_medium, 21.0, 26.0))
                .color(c.text_base)
                .nowrap(),
        );
        if let Some(sub_text) = sub {
            col_el = col_el.child(
                text(sub_text)
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .truncate(),
            );
        }
        col_el
    };

    let cost_val = if h.cost_partial {
        format!("{}+", format_usd(h.cost_usd))
    } else {
        format_usd(h.cost_usd)
    };
    let cost_sub = match cmp {
        Some(vs) => format!("{} est. · {vs}", format_usd(h.estimated_usd)),
        None => format!("{} estimated", format_usd(h.estimated_usd)),
    };

    row()
        .w_full()
        .py(4.0)
        .child(cell(
            "Total cost",
            cost_val,
            h.cost_delta_pct.map(|d| (format_delta_pct(d), false, d)),
            Some(cost_sub),
            true,
        ))
        .child(cell(
            "Blended tokens",
            format_tokens_m(h.tokens_m),
            h.tokens_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            Some(format!(
                "{} cache read",
                format_tokens_m(data.token_mix.cache_read_m)
            )),
            false,
        ))
        .child(cell(
            "Sessions",
            format_count(h.sessions),
            h.sessions_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            Some(format!("{} subagents", format_count(h.subagents))),
            false,
        ))
        .child(cell(
            "Turns",
            format_count(h.turns),
            h.turns_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            Some(format!(
                "{} failed · {} interrupted",
                h.failed_turns, h.interrupted_turns
            )),
            false,
        ))
        .child(cell(
            "From cache",
            format!("{}%", h.cache_share_pct),
            h.cache_delta_pts.map(|d| (format_delta_pts(d), true, d)),
            Some(format!("saved ≈ {} (est.)", format_usd(h.cache_saved_usd))),
            false,
        ))
}

fn chart_section(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    // Inline control bar: Measure on left, Breakdown + Selected/Actual on right.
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

    let breakdown_labels: Vec<&str> = MetricsBreakdown::ALL.iter().map(|b| b.label()).collect();
    let breakdown_seg = SegmentedControl::new(&breakdown_labels, Some(state.breakdown.index()))
        .label("Breakdown")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&b) = MetricsBreakdown::ALL.get(idx) {
                w.prototype_metrics.set_breakdown(b);
            }
        })
        .build(kit);

    let mut right_controls = row().gap(10.0).center_y().child(
        row()
            .gap(6.0)
            .center_y()
            .child(text("By").font(kit.ty.small).color(c.text_muted))
            .child(breakdown_seg),
    );

    if state.breakdown == MetricsBreakdown::Model {
        let mv_labels: Vec<&str> = ModelViewMode::ALL.iter().map(|v| v.label()).collect();
        let mv_seg = SegmentedControl::new(&mv_labels, Some(state.model_view.index()))
            .label("Model attribution")
            .fit()
            .on_pick(|w: &mut Window, idx, _| {
                if let Some(&v) = ModelViewMode::ALL.get(idx) {
                    w.prototype_metrics.set_model_view(v);
                }
            })
            .build(kit);
        right_controls = right_controls.child(mv_seg);
    }

    let controls_row = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(measure_seg)
        .child(right_controls);

    // Optional selected-bucket banner when a user clicks any bar.
    let mut section = col().w_full().gap(14.0).child(controls_row);
    if let Some(sel) = state.selected_bucket
        && let Some(bucket) = data.buckets.get(sel)
    {
        let figure = format_measure(data.measure, bucket_value(data, sel, data.measure), false);
        section = section.child(
            row()
                .w_full()
                .px(12.0)
                .py(7.0)
                .radius(kit.radius.md)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .justify_between()
                .center_y()
                .child(
                    row()
                        .gap(10.0)
                        .center_y()
                        .child(
                            text(bucket.full_label.clone())
                                .font(kit.ty.ui_medium)
                                .color(c.text_base),
                        )
                        .child(text(figure).font(kit.ty.mono).color(c.text_base))
                        .child(
                            text(format!(
                                "{} sessions · {} turns",
                                bucket.sessions, bucket.turns
                            ))
                            .font(kit.ty.small)
                            .color(c.text_muted),
                        ),
                )
                .child(
                    text("Clear selection")
                        .font(kit.ty.small_medium)
                        .color(c.text_accent)
                        .cursor(Cursor::Pointer)
                        .on_press(|w: &mut Window| {
                            w.prototype_metrics.selected_bucket = None;
                        }),
                ),
        );
    }

    // Stacked bar chart.
    section = section.child(stacked_bar_chart(
        data,
        &state.hidden_series,
        state.selected_bucket,
        196.0,
        styles,
    ));

    // Inline toggleable series legend (2-column compact rows with proportional bars).
    let mut legend_rows = col().w_full().gap(6.0);
    let max_val = data
        .series
        .iter()
        .map(|s| {
            state
                .selected_bucket
                .and_then(|b| s.values.get(b).copied())
                .unwrap_or(s.total)
        })
        .fold(0.0f32, f32::max)
        .max(0.001);

    let bucket_sum: f32 = if let Some(b) = state.selected_bucket {
        data.series
            .iter()
            .map(|s| s.values.get(b).copied().unwrap_or(0.0))
            .sum::<f32>()
            .max(0.001)
    } else {
        data.series.iter().map(|s| s.total).sum::<f32>().max(0.001)
    };

    for (idx, s) in data.series.iter().enumerate() {
        let hidden = state.hidden_series.contains(&idx);
        let val = state
            .selected_bucket
            .and_then(|b| s.values.get(b).copied())
            .unwrap_or(s.total);
        let pct = (val / bucket_sum) * 100.0;
        let color = s.tone.color(&styles.charts);
        let swatch = if hidden { color.alpha(0.25) } else { color };

        let row_el = kit
            .interactive(
                row()
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(kit.radius.sm)
                    .center_y()
                    .gap(10.0)
                    .child(el().size(9.0, 9.0).radius(2.5).fill(swatch))
                    .child(
                        row()
                            .w(210.0)
                            .gap(6.0)
                            .center_y()
                            .child(
                                text(s.label.to_owned())
                                    .font(kit.ty.ui_compact)
                                    .color(if hidden { c.text_faint } else { c.text_base })
                                    .truncate(),
                            )
                            .children(s.sublabel.map(|sub| {
                                text(sub.to_owned())
                                    .font(kit.ty.small)
                                    .color(c.text_faint)
                                    .nowrap()
                            })),
                    )
                    .child(el().grow(1.0).min_w(0.0).child(share_bar(
                        val / max_val,
                        6.0,
                        swatch,
                        kit,
                    )))
                    .child(
                        row()
                            .w(118.0)
                            .justify_end()
                            .gap(10.0)
                            .child(
                                text(format_measure(data.measure, val, s.is_partial))
                                    .font(kit.ty.mono)
                                    .color(if hidden { c.text_faint } else { c.text_base })
                                    .nowrap(),
                            )
                            .child(
                                row().w(34.0).justify_end().child(
                                    text(format!("{pct:.0}%"))
                                        .font(kit.ty.mono)
                                        .color(c.text_muted)
                                        .nowrap(),
                                ),
                            ),
                    ),
            )
            .cursor(Cursor::Pointer)
            .help("Click to toggle series visibility")
            .on_press(move |w: &mut Window| {
                w.prototype_metrics.toggle_series(idx);
            });
        legend_rows = legend_rows.child(row_el);
    }

    section = section.child(legend_rows);

    // Token composition ribbon directly underneath.
    section = section.child(
        col()
            .w_full()
            .pt(6.0)
            .gap(6.0)
            .child(
                row()
                    .justify_between()
                    .child(
                        text("Token mix")
                            .font(kit.ty.small_medium)
                            .color(c.text_muted),
                    )
                    .child(
                        text("Fresh input vs cache reads, writes, and output")
                            .font(kit.ty.small)
                            .color(c.text_faint),
                    ),
            )
            .child(token_mix_strip(&data.token_mix, false, styles)),
    );

    section
}

fn section_block(title: &str, subtitle: Option<&str>, content: El, kit: &Kit) -> El {
    let mut head = row().w_full().justify_between().center_y().pb(8.0).child(
        text(title.to_owned())
            .font(kit.ty.ui_medium)
            .color(kit.c.text_base),
    );
    if let Some(sub) = subtitle {
        head = head.child(
            text(sub.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    }
    col().w_full().child(head).child(content)
}

fn turns_section(data: &MetricsDataset, selected_bin: Option<usize>, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let t = &data.turns;

    let stats_line = row()
        .w_full()
        .pb(8.0)
        .justify_between()
        .center_y()
        .child(
            row()
                .gap(14.0)
                .child(stat_inline("Median", t.median, kit))
                .child(stat_inline("p90", t.p90, kit))
                .child(stat_inline("Longest", t.longest, kit)),
        )
        .child(
            row()
                .gap(10.0)
                .child(
                    text(format!("✓ {}", format_count(t.completed)))
                        .font(kit.ty.small_medium)
                        .color(c.success.fg),
                )
                .child(
                    text(format!("✗ {}", format_count(t.failed)))
                        .font(kit.ty.small_medium)
                        .color(c.danger.fg),
                )
                .child(
                    text(format!("⊘ {}", format_count(t.interrupted)))
                        .font(kit.ty.small_medium)
                        .color(c.warning.fg),
                ),
        );

    let content = col()
        .w_full()
        .child(stats_line)
        .child(turn_duration_histogram(t.bins, selected_bin, 64.0, styles));

    section_block("Turns", Some("Settle duration & outcomes"), content, kit)
}

fn stat_inline(label: &str, value: &str, kit: &Kit) -> El {
    row()
        .gap(5.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
        .child(
            text(value.to_owned())
                .font(kit.ty.mono)
                .color(kit.c.text_base),
        )
}

fn telemetry_trio(data: &MetricsDataset, kit: &Kit) -> El {
    let c = &kit.c;
    let cmp = &data.compactions;
    let app = &data.approvals;
    let accepted = app.accepted + app.accepted_for_session;
    let declined = app.declined + app.declined_and_interrupted;

    let row_item = |title: &str, primary: String, detail: String| {
        col()
            .grow(1.0)
            .min_w(0.0)
            .padding(12.0)
            .radius(kit.radius.md)
            .fill(c.layer_01)
            .border(1.0, c.border_muted)
            .gap(4.0)
            .child(
                text(title.to_owned())
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
            .child(text(primary).font(kit.ty.ui_medium).color(c.text_base))
            .child(text(detail).font(kit.ty.small).color(c.text_faint).wrap())
    };

    row()
        .w_full()
        .gap(10.0)
        .child(row_item(
            "Cache savings",
            format!("≈ {} saved", format_usd(data.headline.cache_saved_usd)),
            format!(
                "{}% of input served from cache at current rates",
                data.headline.cache_share_pct
            ),
        ))
        .child(row_item(
            "Compactions",
            format!("{} total · {}% freed", cmp.total, cmp.freed_pct),
            format!(
                "{} auto · {} manual · {} scheduled · {} failed",
                cmp.automatic, cmp.manual, cmp.scheduled, cmp.failed
            ),
        ))
        .child(row_item(
            "Approvals",
            format!("{} asked", app.asked),
            format!(
                "✓ {accepted} ({} for session) · ✗ {declined} ({} interrupted)",
                app.accepted_for_session, app.declined_and_interrupted
            ),
        ))
}

fn top_sessions_section(data: &MetricsDataset, kit: &Kit) -> El {
    let c = &kit.c;
    let mut list = col().w_full().gap(2.0);
    for session in data.top_sessions.iter().take(5) {
        let cost = format_measure(MetricsMeasure::Cost, session.cost_usd, session.is_partial);
        list = list.child(
            kit.interactive(
                row()
                    .w_full()
                    .px(8.0)
                    .py(6.0)
                    .radius(kit.radius.sm)
                    .gap(10.0)
                    .center_y()
                    .child(
                        text(cost)
                            .font(kit.ty.mono)
                            .color(c.text_base)
                            .w(56.0)
                            .nowrap(),
                    )
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(1.0)
                            .child(
                                text(session.title.to_owned())
                                    .font(kit.ty.ui_compact)
                                    .color(c.text_base)
                                    .truncate(),
                            )
                            .child(
                                text(format!("{} · {}", session.model, session.workspace))
                                    .font(kit.ty.small)
                                    .color(c.text_faint)
                                    .truncate(),
                            ),
                    ),
            )
            .cursor(Cursor::Pointer)
            .help("Opens session (stubbed in prototype)"),
        );
    }
    section_block("Most expensive sessions", None, list, kit)
}

fn workspaces_section(data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let max_cost = data
        .workspaces
        .first()
        .map(|w| w.cost_usd)
        .unwrap_or(1.0)
        .max(0.01);

    let mut list = col().w_full().gap(7.0);
    for ws in data.workspaces.iter().take(5) {
        let color = ws.tone.color(&styles.charts);
        list = list.child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(
                    text(ws.name.to_owned())
                        .font(kit.ty.ui_compact)
                        .color(c.text_base)
                        .w(88.0)
                        .truncate(),
                )
                .child(el().grow(1.0).min_w(0.0).child(share_bar(
                    ws.cost_usd / max_cost,
                    6.0,
                    color,
                    kit,
                )))
                .child(
                    text(format_usd(ws.cost_usd))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(58.0)
                        .nowrap(),
                ),
        );
    }
    section_block("Workspaces by cost", None, list, kit)
}

fn delegation_section(data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;

    let mut stacked = row()
        .w_full()
        .h(8.0)
        .radius(999.0)
        .clip_rounded(999.0)
        .fill(c.layer_02)
        .gap(1.5);
    for item in &data.delegation {
        if item.share_pct > 0.0 {
            stacked = stacked.child(
                el().grow(item.share_pct)
                    .h_full()
                    .fill(item.tone.color(&styles.charts)),
            );
        }
    }

    let mut rows = col().w_full().pt(8.0).gap(5.0);
    for item in &data.delegation {
        let mut label_row = row()
            .gap(6.0)
            .center_y()
            .grow(1.0)
            .child(
                el().size(7.0, 7.0)
                    .radius(2.0)
                    .fill(item.tone.color(&styles.charts)),
            )
            .child(
                text(item.label.to_owned())
                    .font(kit.ty.small)
                    .color(c.text_base),
            );
        if let Some(note) = item.note {
            label_row = label_row.child(
                text(format!("({note})"))
                    .font(kit.ty.small)
                    .color(c.text_faint),
            );
        }
        rows = rows.child(
            row()
                .w_full()
                .center_y()
                .child(label_row)
                .child(
                    text(format!("{:.0}%", item.share_pct))
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .w(36.0),
                )
                .child(
                    text(format_usd(item.cost_usd))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(56.0),
                ),
        );
    }

    rows = rows.child(
        text("A Claude session's native subagents are included in its own cost.")
            .font(kit.ty.small)
            .color(c.text_faint)
            .pt(4.0)
            .wrap(),
    );

    section_block(
        "Delegation",
        Some("Cost by session role"),
        col().w_full().child(stacked).child(rows),
        kit,
    )
}

fn tools_section(data: &MetricsDataset, sort: ToolsSort, kit: &Kit) -> El {
    let c = &kit.c;
    let mut sorted = data.tools.clone();
    if sort == ToolsSort::Failures {
        sorted.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| b.uses.cmp(&a.uses)));
    }

    let header = row()
        .w_full()
        .pb(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            text("Tool")
                .font(kit.ty.small)
                .color(c.text_faint)
                .grow(1.0),
        )
        .child(
            text(if sort == ToolsSort::Uses {
                "Uses ↓"
            } else {
                "Uses"
            })
            .font(kit.ty.small)
            .color(if sort == ToolsSort::Uses {
                c.text_base
            } else {
                c.text_faint
            })
            .w(60.0)
            .cursor(Cursor::Pointer)
            .on_press(|w: &mut Window| w.prototype_metrics.tools_sort = ToolsSort::Uses),
        )
        .child(
            text(if sort == ToolsSort::Failures {
                "Failed ↓"
            } else {
                "Failed"
            })
            .font(kit.ty.small)
            .color(if sort == ToolsSort::Failures {
                c.text_base
            } else {
                c.text_faint
            })
            .w(56.0)
            .cursor(Cursor::Pointer)
            .on_press(|w: &mut Window| w.prototype_metrics.tools_sort = ToolsSort::Failures),
        );

    let mut list = col().w_full().gap(4.0).child(header);
    for tool in sorted.iter().take(6) {
        let name = match tool.server {
            Some(srv) => format!("{srv} · {}", tool.name),
            None => tool.name.to_owned(),
        };
        list = list.child(
            row()
                .w_full()
                .py(2.0)
                .center_y()
                .child(
                    text(name)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    text(format_count(tool.uses))
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .w(60.0),
                )
                .child(
                    text(format_count(tool.failed))
                        .font(kit.ty.mono)
                        .color(if tool.failed > 0 {
                            c.danger.fg
                        } else {
                            c.text_faint
                        })
                        .w(56.0),
                ),
        );
    }

    let sort_btn = text(match sort {
        ToolsSort::Uses => "Sort by failures",
        ToolsSort::Failures => "Sort by uses",
    })
    .font(kit.ty.small)
    .color(c.text_accent)
    .cursor(Cursor::Pointer)
    .on_press(|w: &mut Window| w.prototype_metrics.toggle_tools_sort());

    col()
        .w_full()
        .child(
            row()
                .w_full()
                .pb(8.0)
                .justify_between()
                .center_y()
                .child(text("Tools used").font(kit.ty.ui_medium).color(c.text_base))
                .child(sort_btn),
        )
        .child(list)
}
