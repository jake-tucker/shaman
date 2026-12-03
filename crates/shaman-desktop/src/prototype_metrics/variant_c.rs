//! Variant C — "Command sheet":
//!
//! Opens as an elevated modal overlay sheet (`980×680 pt`) over a scrim so the reader's active
//! session remains dimmed right behind it (matching Settings / Providers ergonomics). Inside,
//! a `212 pt` left navigation rail carries live summary figures beside each section, paired
//! with a focused, uncluttered single-topic detail canvas on the right.

use rune::{Cursor, El, ScrollSpec, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, SegmentedControl,
};

use crate::theme::Styles;
use crate::window::Window;

use super::charts::{
    delta_badge, share_bar, stacked_bar_chart, token_mix_strip, turn_duration_histogram,
    weekday_heatmap,
};
use super::data::{
    MetricsBreakdown, MetricsDataset, MetricsMeasure, MetricsRange, ModelViewMode, ToolsSort,
    format_count, format_delta_pct, format_measure, format_tokens_m, format_usd,
};
use super::{SheetSection, outlook_label};

/// Renders Variant C (`Command sheet`) as a modal overlay into `layer`.
pub(crate) fn view_overlay(
    window: &Window,
    data: &MetricsDataset,
    styles: &Styles,
    layer: &mut Vec<El>,
) {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    let sheet_w = (window.layout_width - 48.0).clamp(620.0, 980.0);
    let sheet_h = (window.viewport[1] - 88.0).clamp(460.0, 660.0);

    // Sheet header bar.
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

    let close_btn = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .label("Close metrics")
        .on_press(|w: &mut Window| w.prototype_metrics.close())
        .build(kit)
        .size(24.0, 24.0);

    let header = row()
        .w_full()
        .h(52.0)
        .px(18.0)
        .justify_between()
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(text("Metrics").font(kit.ty.body_medium).color(c.text_base))
                .child(
                    text(format!("· {}", outlook_label(window)))
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        )
        .child(range_seg)
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(
                    Button::new("Refresh")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|w: &mut Window| w.prototype_metrics.refresh_count += 1)
                        .build(kit),
                )
                .child(close_btn),
        );

    // Left navigation rail with live summary pills.
    let h = &data.headline;
    let rail_badges = [
        (SheetSection::Overview, format_usd(h.cost_usd)),
        (
            SheetSection::Models,
            format!("{} models", data.series.len()),
        ),
        (
            SheetSection::Workspaces,
            format!("{} sess.", format_count(h.sessions)),
        ),
        (
            SheetSection::Schedule,
            format!("{} turns", format_count(h.turns)),
        ),
        (
            SheetSection::Efficiency,
            format!("{}% cache", h.cache_share_pct),
        ),
    ];

    let mut rail = col()
        .w(224.0)
        .h_full()
        .padding(12.0)
        .gap(4.0)
        .fill(c.bg_base)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
        .child(
            text("Sections")
                .font(kit.ty.small_medium)
                .color(c.text_faint)
                .px(8.0)
                .pb(4.0),
        );

    for (section, badge) in rail_badges {
        let active = state.sheet_section == section;
        let item = kit
            .interactive(
                row()
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .radius(kit.radius.md)
                    .fill(if active { c.layer_02 } else { c.bg_base })
                    .justify_between()
                    .center_y()
                    .gap(6.0)
                    .child(
                        text(section.label().to_owned())
                            .font(if active { kit.ty.ui_medium } else { kit.ty.ui })
                            .color(if active { c.text_base } else { c.text_muted })
                            .truncate()
                            .min_w(0.0),
                    )
                    .child(
                        text(badge)
                            .font(kit.ty.mono)
                            .color(if active { c.text_base } else { c.text_faint })
                            .nowrap(),
                    ),
            )
            .cursor(Cursor::Pointer)
            .on_press(move |w: &mut Window| w.prototype_metrics.sheet_section = section);
        rail = rail.child(item);
    }

    // Rail footer with quick summary card.
    rail = rail.child(el().grow(1.0)).child(
        col()
            .w_full()
            .padding(10.0)
            .radius(kit.radius.md)
            .fill(c.layer_01)
            .border(1.0, c.border_muted)
            .gap(4.0)
            .child(
                text(data.range.date_span())
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            )
            .child(
                text(format!(
                    "{} tokens · {} saved by cache",
                    format_tokens_m(h.tokens_m),
                    format_usd(h.cache_saved_usd)
                ))
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap(),
            ),
    );

    // Focused right-hand detail canvas.
    let detail_content = match state.sheet_section {
        SheetSection::Overview => section_overview(window, data, styles),
        SheetSection::Models => section_models(window, data, styles),
        SheetSection::Workspaces => section_workspaces(data, styles),
        SheetSection::Schedule => section_schedule(window, data, styles),
        SheetSection::Efficiency => section_efficiency(window, data, styles),
    };

    let detail_pane = col()
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(col().w_full().padding(22.0).gap(18.0).child(detail_content));

    let body = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(rail)
        .child(detail_pane);

    let footer = row()
        .w_full()
        .h(40.0)
        .px(18.0)
        .justify_between()
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            text("Snapshot read on demand — press Refresh to re-read from server.")
                .font(kit.ty.small)
                .color(c.text_faint),
        )
        .child(text("Esc closes").font(kit.ty.small).color(c.text_faint));

    let mut sheet = col()
        .key("prototype-variant-c-sheet")
        .role("dialog")
        .label("Metrics")
        .w(sheet_w)
        .h(sheet_h)
        .radius(12.0)
        .clip_rounded(12.0)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(header)
        .child(body)
        .child(footer);

    for shadow in kit.shadow_layers(&kit.elevation.overlay) {
        sheet = sheet.box_shadow(shadow);
    }

    layer.push(
        el().key("prototype-variant-c-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(c.scrim)
            .hit()
            .on_press(|w: &mut Window| w.prototype_metrics.close()),
    );
    layer.push(
        col()
            .key("prototype-variant-c-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(48.0))
            .center()
            .child(sheet),
    );
}

fn section_overview(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;
    let h = &data.headline;

    let kpi_tile = |label: &str, val: String, delta: Option<(String, bool, i32)>, sub: String| {
        let mut top = row().w_full().justify_between().center_y().child(
            text(label.to_owned())
                .font(kit.ty.small)
                .color(c.text_muted),
        );
        if let Some((dl, good, raw)) = delta {
            top = top.child(delta_badge(dl, good, raw, kit));
        }
        col()
            .grow(1.0)
            .min_w(0.0)
            .padding(12.0)
            .radius(kit.radius.md)
            .fill(c.bg_base)
            .border(1.0, c.border_muted)
            .gap(3.0)
            .child(top)
            .child(
                text(val)
                    .font(super::display_font(kit.ty.body_medium, 19.0, 24.0))
                    .color(c.text_base),
            )
            .child(text(sub).font(kit.ty.small).color(c.text_faint).truncate())
    };

    let kpis = row()
        .w_full()
        .gap(10.0)
        .child(kpi_tile(
            "Cost",
            format_usd(h.cost_usd),
            h.cost_delta_pct.map(|d| (format_delta_pct(d), false, d)),
            format!("{} est.", format_usd(h.estimated_usd)),
        ))
        .child(kpi_tile(
            "Tokens",
            format_tokens_m(h.tokens_m),
            h.tokens_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            format!("{}% from cache", h.cache_share_pct),
        ))
        .child(kpi_tile(
            "Sessions",
            format_count(h.sessions),
            h.sessions_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            format!("{} subagents", h.subagents),
        ))
        .child(kpi_tile(
            "Turns",
            format_count(h.turns),
            h.turns_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            format!("{} failed · {} intr.", h.failed_turns, h.interrupted_turns),
        ));

    let m_labels: Vec<&str> = MetricsMeasure::ALL.iter().map(|m| m.label()).collect();
    let b_labels: Vec<&str> = MetricsBreakdown::ALL.iter().map(|b| b.label()).collect();
    let controls = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(
            SegmentedControl::new(&m_labels, Some(state.measure.index()))
                .fit()
                .on_pick(|w: &mut Window, i, _| {
                    if let Some(&m) = MetricsMeasure::ALL.get(i) {
                        w.prototype_metrics.set_measure(m);
                    }
                })
                .build(kit),
        )
        .child(
            SegmentedControl::new(&b_labels, Some(state.breakdown.index()))
                .fit()
                .on_pick(|w: &mut Window, i, _| {
                    if let Some(&b) = MetricsBreakdown::ALL.get(i) {
                        w.prototype_metrics.set_breakdown(b);
                    }
                })
                .build(kit),
        );

    let mut legend = row().w_full().flex_wrap().gap(12.0).pt(4.0);
    for (idx, s) in data.series.iter().enumerate() {
        let hidden = state.hidden_series.contains(&idx);
        let color = s.tone.color(&styles.charts);
        legend = legend.child(
            row()
                .gap(5.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .on_press(move |w: &mut Window| w.prototype_metrics.toggle_series(idx))
                .child(el().size(8.0, 8.0).radius(2.0).fill(if hidden {
                    color.alpha(0.25)
                } else {
                    color
                }))
                .child(
                    text(format!("{} {:.0}%", s.label, s.share_pct))
                        .font(kit.ty.small)
                        .color(if hidden { c.text_faint } else { c.text_muted }),
                ),
        );
    }

    let chart_box = col()
        .w_full()
        .padding(14.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(12.0)
        .child(controls)
        .child(stacked_bar_chart(
            data,
            &state.hidden_series,
            state.selected_bucket,
            178.0,
            styles,
        ))
        .child(legend);

    // Compact top 3 sessions strip.
    let mut top_s = col()
        .w_full()
        .padding(14.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text("Most expensive sessions")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    text("See all →")
                        .font(kit.ty.small)
                        .color(c.text_accent)
                        .cursor(Cursor::Pointer)
                        .on_press(|w: &mut Window| {
                            w.prototype_metrics.sheet_section = SheetSection::Workspaces;
                        }),
                ),
        );
    for s in data.top_sessions.iter().take(3) {
        top_s = top_s.child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    text(format_measure(
                        MetricsMeasure::Cost,
                        s.cost_usd,
                        s.is_partial,
                    ))
                    .font(kit.ty.mono)
                    .color(c.text_base)
                    .w(56.0),
                )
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
                        .color(c.text_faint),
                ),
        );
    }

    col()
        .w_full()
        .gap(14.0)
        .child(kpis)
        .child(chart_box)
        .child(top_s)
}

fn section_models(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    let mv_labels: Vec<&str> = ModelViewMode::ALL.iter().map(|v| v.label()).collect();
    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Models & providers")
                        .font(kit.ty.body_medium)
                        .color(c.text_base),
                )
                .child(
                    text("Compare routed selections against actual models executed")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                ),
        )
        .child(
            SegmentedControl::new(&mv_labels, Some(state.model_view.index()))
                .label("Model view")
                .fit()
                .on_pick(|w: &mut Window, idx, _| {
                    if let Some(&v) = ModelViewMode::ALL.get(idx) {
                        w.prototype_metrics.set_breakdown(MetricsBreakdown::Model);
                        w.prototype_metrics.set_model_view(v);
                    }
                })
                .build(kit),
        );

    let model_data = super::data::dataset(
        state.range,
        state.measure,
        MetricsBreakdown::Model,
        state.model_view,
    );
    let max_m = model_data
        .series
        .iter()
        .map(|s| s.total)
        .fold(0.0f32, f32::max)
        .max(0.01);

    let mut rows = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(10.0);
    for s in &model_data.series {
        let color = s.tone.color(&styles.charts);
        rows = rows.child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(el().size(9.0, 9.0).radius(2.5).fill(color))
                .child(
                    col()
                        .w(170.0)
                        .child(
                            text(s.label.to_owned())
                                .font(kit.ty.ui_compact)
                                .color(c.text_base),
                        )
                        .children(s.sublabel.map(|sub| {
                            text(sub.to_owned()).font(kit.ty.small).color(c.text_faint)
                        })),
                )
                .child(
                    el().grow(1.0)
                        .child(share_bar(s.total / max_m, 7.0, color, kit)),
                )
                .child(
                    text(format_measure(state.measure, s.total, s.is_partial))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(74.0),
                )
                .child(
                    text(format!("{:.0}%", s.share_pct))
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .w(36.0),
                ),
        );
    }

    let mix_box = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(8.0)
        .child(
            text("Token composition")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(token_mix_strip(&data.token_mix, false, styles));

    col()
        .w_full()
        .gap(14.0)
        .child(header)
        .child(rows)
        .child(mix_box)
}

fn section_workspaces(data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let max_ws = data
        .workspaces
        .first()
        .map(|w| w.cost_usd)
        .unwrap_or(1.0)
        .max(0.01);

    let mut ws_box = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(9.0)
        .child(
            text("Workspaces by cost")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );
    for ws in &data.workspaces {
        ws_box = ws_box.child(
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
                .child(el().grow(1.0).child(share_bar(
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

    let mut deleg_box = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(8.0)
        .child(
            text("Delegation by role")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );
    for d in &data.delegation {
        deleg_box = deleg_box.child(
            row()
                .w_full()
                .center_y()
                .gap(10.0)
                .child(
                    text(d.label.to_owned())
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .w(104.0),
                )
                .child(el().grow(1.0).child(share_bar(
                    d.share_pct / 100.0,
                    6.0,
                    d.tone.color(&styles.charts),
                    kit,
                )))
                .child(
                    text(format!("{:.0}%", d.share_pct))
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .w(36.0),
                )
                .child(
                    text(format_usd(d.cost_usd))
                        .font(kit.ty.mono)
                        .color(c.text_base)
                        .w(58.0),
                ),
        );
    }

    let mut sess_box = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(6.0)
        .child(
            text("Most expensive sessions")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        );
    for s in &data.top_sessions {
        sess_box = sess_box.child(
            row()
                .w_full()
                .py(3.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(format_measure(
                        MetricsMeasure::Cost,
                        s.cost_usd,
                        s.is_partial,
                    ))
                    .font(kit.ty.mono)
                    .color(c.text_base)
                    .w(58.0),
                )
                .child(
                    text(s.title.to_owned())
                        .font(kit.ty.ui_compact)
                        .color(c.text_base)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    text(s.model.to_owned())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .w(104.0)
                        .truncate(),
                )
                .child(
                    text(s.workspace.to_owned())
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .w(68.0)
                        .truncate(),
                ),
        );
    }

    col()
        .w_full()
        .gap(14.0)
        .child(ws_box)
        .child(deleg_box)
        .child(sess_box)
}

fn section_schedule(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    let heat = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(
            text("When you work (turns by local hour)")
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(weekday_heatmap(
            &data.heatmap,
            data.heatmap_peak,
            state.selected_heatmap,
            3.5,
            20.0,
            styles,
        ));

    let t = &data.turns;
    let turns = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .child(
                    text("Turn durations")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "median {} · p90 {} · longest {}",
                        t.median, t.p90, t.longest
                    ))
                    .font(kit.ty.mono)
                    .color(c.text_muted),
                ),
        )
        .child(turn_duration_histogram(
            t.bins,
            state.selected_duration_bin,
            84.0,
            styles,
        ));

    col().w_full().gap(14.0).child(heat).child(turns)
}

fn section_efficiency(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let sort = window.prototype_metrics.tools_sort;
    let cmp = &data.compactions;
    let app = &data.approvals;
    let accepted = app.accepted + app.accepted_for_session;
    let declined = app.declined + app.declined_and_interrupted;

    let cards = row()
        .w_full()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .padding(14.0)
                .radius(kit.radius.md)
                .fill(c.bg_base)
                .border(1.0, c.border_muted)
                .gap(4.0)
                .child(text("Cache").font(kit.ty.small).color(c.text_muted))
                .child(
                    text(format!("{}% from cache", data.headline.cache_share_pct))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "Saved ≈ {} (est.)",
                        format_usd(data.headline.cache_saved_usd)
                    ))
                    .font(kit.ty.small)
                    .color(c.success.fg),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .padding(14.0)
                .radius(kit.radius.md)
                .fill(c.bg_base)
                .border(1.0, c.border_muted)
                .gap(4.0)
                .child(text("Compactions").font(kit.ty.small).color(c.text_muted))
                .child(
                    text(format!("{} total · {}% freed", cmp.total, cmp.freed_pct))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} auto · {} manual · {} sched.",
                        cmp.automatic, cmp.manual, cmp.scheduled
                    ))
                    .font(kit.ty.small)
                    .color(c.text_faint),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .padding(14.0)
                .radius(kit.radius.md)
                .fill(c.bg_base)
                .border(1.0, c.border_muted)
                .gap(4.0)
                .child(text("Approvals").font(kit.ty.small).color(c.text_muted))
                .child(
                    text(format!("{} asked", app.asked))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text(format!("✓ {accepted} accepted · ✗ {declined} declined"))
                        .font(kit.ty.small)
                        .color(c.text_faint),
                ),
        );

    let mut tools = data.tools.clone();
    if sort == ToolsSort::Failures {
        tools.sort_by(|a, b| b.failed.cmp(&a.failed).then_with(|| b.uses.cmp(&a.uses)));
    }
    let mut table = col()
        .w_full()
        .padding(16.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .pb(4.0)
                .child(text("Tools used").font(kit.ty.ui_medium).color(c.text_base))
                .child(
                    text(if sort == ToolsSort::Uses {
                        "Sorted by uses · flip"
                    } else {
                        "Sorted by failures · flip"
                    })
                    .font(kit.ty.small)
                    .color(c.text_accent)
                    .cursor(Cursor::Pointer)
                    .on_press(|w: &mut Window| w.prototype_metrics.toggle_tools_sort()),
                ),
        );

    for t in &tools {
        let name = match t.server {
            Some(srv) => format!("{srv} · {}", t.name),
            None => t.name.to_owned(),
        };
        table = table.child(
            row()
                .w_full()
                .py(3.0)
                .center_y()
                .child(
                    text(name)
                        .font(kit.ty.ui_compact)
                        .color(c.text_base)
                        .grow(1.0),
                )
                .child(
                    text(format!("{} uses", format_count(t.uses)))
                        .font(kit.ty.mono)
                        .color(c.text_muted)
                        .w(84.0),
                )
                .child(
                    text(format!("{} failed", t.failed))
                        .font(kit.ty.mono)
                        .color(if t.failed > 0 {
                            c.danger.fg
                        } else {
                            c.text_faint
                        })
                        .w(74.0),
                ),
        );
    }

    col().w_full().gap(14.0).child(cards).child(table)
}
