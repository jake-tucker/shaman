//! Variant D — "Executive pulse":
//!
//! Visual-first Bento card dashboard in the main pane (Aside tucked). Embraces GPU vector
//! graphics for at-a-glance pattern recognition: a Hero Spend & Volume card beside a live
//! GPU Donut / Ring composition card (switchable between Model / Provider / Workspace /
//! Delegation), four sparkline KPI cards, a rounded pill-dot Activity Rhythm heatmap with
//! peak-hour badge, and a tabbed Leaderboard card (`Top sessions` / `Workspaces` / `Tools`).

use rune::{Cursor, El, ScrollSpec, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, SegmentedControl};

use crate::theme::Styles;
use crate::window::Window;

use super::charts::{
    delta_badge, donut_chart, mini_sparkline_bars, share_bar, token_mix_strip, trend_area_chart,
    weekday_heatmap,
};
use super::data::{
    DAY_NAMES, MetricsBreakdown, MetricsDataset, MetricsMeasure, MetricsRange, format_count,
    format_delta_pct, format_delta_pts, format_measure, format_tokens_m, format_usd,
};
use super::{LeaderboardTab, RingDimension, outlook_label};

/// Renders Variant D (`Executive pulse`) inside the main pane.
pub(crate) fn view(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    // Display header with date subtitle & floating range pills.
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
        .justify_between()
        .items_end()
        .child(
            col()
                .gap(2.0)
                .child(
                    text("Usage & insights")
                        .font(super::display_font(kit.ty.body_medium, 22.0, 26.0))
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} · {}",
                        data.range.date_span(),
                        outlook_label(window)
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                ),
        )
        .child(
            row().gap(8.0).center_y().child(range_seg).child(
                Button::new("Close")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .on_press(|w: &mut Window| w.prototype_metrics.close())
                    .build(kit),
            ),
        );

    // Row 1 — Hero Spend Card (left) + Composition Donut Ring Card (right).
    let hero_row = row()
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .items_stretch()
        .child(hero_trend_card(window, data, styles))
        .child(composition_ring_card(window, data, styles));

    // Row 2 — 4 Sparkline Stat Bento Tiles.
    let tiles_row = sparkline_tiles_row(data, styles);

    // Row 3 — Activity Rhythm (pill-dot heatmap + token mix) & Tabbed Leaderboard.
    let deep_row = row()
        .w_full()
        .min_w(0.0)
        .gap(14.0)
        .items_stretch()
        .child(activity_rhythm_column(window, data, styles))
        .child(leaderboard_card(window, data, styles));

    let canvas = col()
        .w_full()
        .max_w(1120.0)
        .px(24.0)
        .pt(20.0)
        .pb(80.0)
        .gap(14.0)
        .child(header)
        .child(hero_row)
        .child(tiles_row)
        .child(deep_row);

    col()
        .key("prototype-variant-d")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(c.bg_base)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(canvas)
}

fn bento_card(kit: &Kit) -> El {
    col()
        .padding(16.0)
        .radius(12.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
}

fn hero_trend_card(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;
    let h = &data.headline;

    let (hero_val, hero_delta, hero_sub) = match state.measure {
        MetricsMeasure::Cost => (
            format_usd(h.cost_usd),
            h.cost_delta_pct.map(|d| (format_delta_pct(d), false, d)),
            format!(
                "{} estimated{}",
                format_usd(h.estimated_usd),
                data.range
                    .compared_with()
                    .map(|vs| format!(" · {vs}"))
                    .unwrap_or_default()
            ),
        ),
        MetricsMeasure::Tokens => (
            format_tokens_m(h.tokens_m),
            h.tokens_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            format!("{}% of input served from cache", h.cache_share_pct),
        ),
        MetricsMeasure::Sessions => (
            format_count(h.sessions),
            h.sessions_delta_pct.map(|d| (format_delta_pct(d), true, d)),
            format!(
                "{} subagents · {} turns",
                h.subagents,
                format_count(h.turns)
            ),
        ),
    };

    let m_labels: Vec<&str> = MetricsMeasure::ALL.iter().map(|m| m.label()).collect();
    let m_seg = SegmentedControl::new(&m_labels, Some(state.measure.index()))
        .label("Measure")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&m) = MetricsMeasure::ALL.get(idx) {
                w.prototype_metrics.set_measure(m);
            }
        })
        .build(kit);

    let mut hero_head = row().gap(10.0).center_y().child(
        text(hero_val)
            .font(super::display_font(kit.ty.body_medium, 28.0, 32.0))
            .color(c.text_base),
    );
    if let Some((dl, good, raw)) = hero_delta {
        hero_head = hero_head.child(delta_badge(dl, good, raw, kit));
    }

    bento_card(kit)
        .grow(1.22)
        .min_w(0.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .items_start()
                .child(
                    col()
                        .gap(2.0)
                        .child(hero_head)
                        .child(text(hero_sub).font(kit.ty.small).color(c.text_faint)),
                )
                .child(m_seg),
        )
        .child(trend_area_chart(
            data,
            &state.hidden_series,
            state.selected_bucket,
            168.0,
            styles,
        ))
}

fn composition_ring_card(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    let dim_labels: Vec<&str> = RingDimension::ALL.iter().map(|d| d.label()).collect();
    let dim_seg = SegmentedControl::new(&dim_labels, Some(state.ring_dim.index()))
        .label("Composition dimension")
        .width(None)
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&dim) = RingDimension::ALL.get(idx) {
                w.prototype_metrics.ring_dim = dim;
            }
        })
        .build(kit);

    type RingData = (
        Vec<(rune::Color, f32)>,
        Vec<(rune::Color, String, String, String)>,
        String,
        String,
    );
    // Build slice data for whichever ring dimension is active.
    let (slices, rows, center_val, center_cap): RingData = match state.ring_dim {
        RingDimension::Delegation => {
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
            (
                sl,
                rs,
                format_usd(data.headline.cost_usd),
                "by role".to_owned(),
            )
        }
        other => {
            let bd = match other {
                RingDimension::Model => MetricsBreakdown::Model,
                RingDimension::Provider => MetricsBreakdown::Provider,
                RingDimension::Workspace => MetricsBreakdown::Workspace,
                RingDimension::Delegation => unreachable!(),
            };
            let dset = super::data::dataset(state.range, state.measure, bd, state.model_view);
            let sl = dset
                .series
                .iter()
                .map(|s| (s.tone.color(&styles.charts), s.share_pct))
                .collect();
            let rs = dset
                .series
                .iter()
                .take(5)
                .map(|s| {
                    (
                        s.tone.color(&styles.charts),
                        s.label.to_owned(),
                        format_measure(state.measure, s.total, s.is_partial),
                        format!("{:.0}%", s.share_pct),
                    )
                })
                .collect();
            let total_text = match state.measure {
                MetricsMeasure::Cost => format_usd(dset.headline.cost_usd),
                MetricsMeasure::Tokens => format_tokens_m(dset.headline.tokens_m),
                MetricsMeasure::Sessions => format_count(dset.headline.sessions),
            };
            (sl, rs, total_text, bd.label().to_lowercase())
        }
    };

    let mut legend = col().grow(1.0).min_w(0.0).gap(6.0);
    for (color, name, figure, pct) in rows {
        legend = legend.child(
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

    bento_card(kit)
        .grow(1.05)
        .min_w(0.0)
        .gap(12.0)
        .child(dim_seg)
        .child(
            row()
                .w_full()
                .grow(1.0)
                .gap(14.0)
                .center_y()
                .child(donut_chart(
                    slices, 128.0, 15.0, center_val, center_cap, kit,
                ))
                .child(legend),
        )
}

fn sparkline_tiles_row(data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let h = &data.headline;
    let t = &data.turns;
    let app = &data.approvals;
    let cmp = &data.compactions;

    let accepted_pct =
        (((app.accepted + app.accepted_for_session) as f32 / app.asked.max(1) as f32) * 100.0)
            .round() as u32;

    // 1. Cache efficiency tile.
    let cache_tile = bento_card(kit)
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Cache efficiency")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .children(
                    h.cache_delta_pts
                        .map(|d| delta_badge(format_delta_pts(d), true, d, kit)),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .items_end()
                .child(
                    text(format!("{}%", h.cache_share_pct))
                        .font(super::display_font(kit.ty.body_medium, 22.0, 26.0))
                        .color(c.text_base),
                )
                .child(
                    text(format!("≈ {} saved", format_usd(h.cache_saved_usd)))
                        .font(kit.ty.small_medium)
                        .color(c.success.fg)
                        .pb(2.0),
                ),
        )
        .child(share_bar(
            h.cache_share_pct as f32 / 100.0,
            6.0,
            styles.charts.series_color(1),
            kit,
        ));

    // 2. Sessions & delegation tile.
    let sessions_tile = bento_card(kit)
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Sessions & subagents")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .children(
                    h.sessions_delta_pct
                        .map(|d| delta_badge(format_delta_pct(d), true, d, kit)),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .items_end()
                .child(
                    text(format_count(h.sessions))
                        .font(super::display_font(kit.ty.body_medium, 22.0, 26.0))
                        .color(c.text_base),
                )
                .child(
                    text(format!("+ {} subagents", h.subagents))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .pb(2.0),
                ),
        )
        .child({
            let mut strip = row()
                .w_full()
                .h(6.0)
                .radius(999.0)
                .clip_rounded(999.0)
                .gap(1.5);
            for d in &data.delegation {
                strip = strip.child(
                    el().grow(d.share_pct)
                        .h_full()
                        .fill(d.tone.color(&styles.charts)),
                );
            }
            strip
        });

    // 3. Turn pace tile with 8-bar mini sparkline.
    let pace_tile = bento_card(kit)
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Turn pace").font(kit.ty.small).color(c.text_muted))
                .child(
                    text(format!("p90 {}", t.p90))
                        .font(kit.ty.mono)
                        .color(c.text_faint),
                ),
        )
        .child(
            row()
                .gap(8.0)
                .items_end()
                .child(
                    text(t.median.to_owned())
                        .font(super::display_font(kit.ty.body_medium, 22.0, 26.0))
                        .color(c.text_base),
                )
                .child(
                    text(format!("{} turns", format_count(h.turns)))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .pb(2.0),
                ),
        )
        .child(mini_sparkline_bars(
            &t.bins,
            18.0,
            styles.charts.series_color(0),
        ));

    // 4. Friction (Approvals & Compactions) tile.
    let friction_tile = bento_card(kit)
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Approvals & compactions")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
                .child(
                    text(format!("{accepted_pct}% ok"))
                        .font(kit.ty.small_medium)
                        .color(c.success.fg),
                ),
        )
        .child(
            row()
                .gap(10.0)
                .items_end()
                .child(
                    text(format_count(app.asked))
                        .font(super::display_font(kit.ty.body_medium, 22.0, 26.0))
                        .color(c.text_base),
                )
                .child(
                    text(format!(
                        "{} compactions ({}% freed)",
                        cmp.total, cmp.freed_pct
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .pb(2.0)
                    .truncate(),
                ),
        )
        .child(
            text(format!(
                "✗ {} failed turns · ⊘ {} interrupted",
                h.failed_turns, h.interrupted_turns
            ))
            .font(kit.ty.small)
            .color(c.text_faint)
            .truncate(),
        );

    row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .child(cache_tile)
        .child(sessions_tile)
        .child(pace_tile)
        .child(friction_tile)
}

fn activity_rhythm_column(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let state = &window.prototype_metrics;

    let rhythm_card = bento_card(kit)
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(
                    text("Activity rhythm")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    row().px(8.0).py(2.0).radius(999.0).fill(c.layer_02).child(
                        text(format!(
                            "Peak {} {:02}:00",
                            DAY_NAMES[data.heatmap_peak.0], data.heatmap_peak.1
                        ))
                        .font(kit.ty.small_medium)
                        .color(c.text_base),
                    ),
                ),
        )
        .child(weekday_heatmap(
            &data.heatmap,
            data.heatmap_peak,
            state.selected_heatmap,
            999.0, // Pill-dot look distinct from square cells!
            15.0,
            styles,
        ));

    let mix_card = bento_card(kit)
        .w_full()
        .gap(8.0)
        .child(text("Token mix").font(kit.ty.ui_medium).color(c.text_base))
        .child(token_mix_strip(&data.token_mix, false, styles));

    col()
        .grow(1.1)
        .min_w(0.0)
        .gap(14.0)
        .child(rhythm_card)
        .child(mix_card)
}

fn leaderboard_card(window: &Window, data: &MetricsDataset, styles: &Styles) -> El {
    let kit = &styles.kit;
    let c = &kit.c;
    let tab = window.prototype_metrics.leaderboard_tab;

    let tab_labels: Vec<&str> = LeaderboardTab::ALL.iter().map(|t| t.label()).collect();
    let tab_seg = SegmentedControl::new(&tab_labels, Some(tab.index()))
        .label("Leaderboard")
        .fit()
        .on_pick(|w: &mut Window, idx, _| {
            if let Some(&t) = LeaderboardTab::ALL.get(idx) {
                w.prototype_metrics.leaderboard_tab = t;
            }
        })
        .build(kit);

    let list = match tab {
        LeaderboardTab::Sessions => {
            let mut l = col().w_full().gap(6.0);
            for (rank, s) in data.top_sessions.iter().enumerate() {
                l = l.child(
                    kit.interactive(
                        row()
                            .w_full()
                            .padding(7.0)
                            .radius(kit.radius.md)
                            .gap(10.0)
                            .center_y()
                            .child(
                                text(format!("{}", rank + 1))
                                    .font(kit.ty.mono)
                                    .color(c.text_faint)
                                    .w(16.0),
                            )
                            .child(
                                col()
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .child(
                                        text(s.title.to_owned())
                                            .font(kit.ty.ui_compact)
                                            .color(c.text_base)
                                            .truncate(),
                                    )
                                    .child(
                                        text(format!(
                                            "{} · {} · {} turns",
                                            s.workspace, s.model, s.turns
                                        ))
                                        .font(kit.ty.small)
                                        .color(c.text_faint)
                                        .truncate(),
                                    ),
                            )
                            .child(
                                text(format_measure(
                                    MetricsMeasure::Cost,
                                    s.cost_usd,
                                    s.is_partial,
                                ))
                                .font(kit.ty.mono)
                                .color(c.text_base)
                                .nowrap(),
                            ),
                    )
                    .cursor(Cursor::Pointer),
                );
            }
            l
        }
        LeaderboardTab::Workspaces => {
            let max_c = data
                .workspaces
                .first()
                .map(|w| w.cost_usd)
                .unwrap_or(1.0)
                .max(0.01);
            let mut l = col().w_full().gap(10.0);
            for ws in &data.workspaces {
                let color = ws.tone.color(&styles.charts);
                l = l.child(
                    col()
                        .w_full()
                        .gap(4.0)
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .child(
                                    row()
                                        .gap(6.0)
                                        .center_y()
                                        .child(el().size(7.0, 7.0).radius(999.0).fill(color))
                                        .child(
                                            text(ws.name.to_owned())
                                                .font(kit.ty.ui_compact)
                                                .color(c.text_base),
                                        )
                                        .child(
                                            text(format!("{} sessions", ws.sessions))
                                                .font(kit.ty.small)
                                                .color(c.text_faint),
                                        ),
                                )
                                .child(
                                    text(format_usd(ws.cost_usd))
                                        .font(kit.ty.mono)
                                        .color(c.text_base),
                                ),
                        )
                        .child(share_bar(ws.cost_usd / max_c, 6.0, color, kit)),
                );
            }
            l
        }
        LeaderboardTab::Tools => {
            let max_u = data.tools.iter().map(|t| t.uses).max().unwrap_or(1).max(1) as f32;
            let mut l = col().w_full().gap(8.0);
            for t in &data.tools {
                let name = match t.server {
                    Some(srv) => format!("{srv} · {}", t.name),
                    None => t.name.to_owned(),
                };
                l = l.child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(10.0)
                        .child(
                            text(name)
                                .font(kit.ty.small)
                                .color(c.text_base)
                                .w(128.0)
                                .truncate(),
                        )
                        .child(el().grow(1.0).min_w(0.0).child(share_bar(
                            t.uses as f32 / max_u,
                            5.0,
                            styles.charts.series_color(0),
                            kit,
                        )))
                        .child(
                            text(format_count(t.uses))
                                .font(kit.ty.mono)
                                .color(c.text_base)
                                .w(46.0),
                        )
                        .child(
                            text(if t.failed > 0 {
                                format!("✗ {}", t.failed)
                            } else {
                                "—".to_owned()
                            })
                            .font(kit.ty.mono)
                            .color(if t.failed > 0 {
                                c.danger.fg
                            } else {
                                c.text_faint
                            })
                            .w(40.0),
                        ),
                );
            }
            l
        }
    };

    bento_card(kit)
        .grow(0.95)
        .min_w(0.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .justify_between()
                .center_y()
                .child(text("Rankings").font(kit.ty.ui_medium).color(c.text_base))
                .child(tab_seg),
        )
        .child(list)
}
